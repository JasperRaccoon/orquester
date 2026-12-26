//! Agent host, the thread index (design 2026-09-23 "thread index and lazy boot", §C).
//!
//! One host-wide SQLite file of rows DERIVED from the per-thread logs: turn boundaries with the byte range each turn owns, activity
//! positions, markers and full text. It serves paged history and cross-thread search. It is a cache (invariant 1): deleted and rebuilt on
//! any doubt, written strictly after the log (invariant 4), and never on the readiness path (invariant 2).
//! - `sqlite.rs`, driver resolution (once, at load) and the file lifecycle;
//! - `schema.rs`, the tables;
//! - `indexer.rs`, domain events → rows, one transaction per batch;
//! - `queries.rs`, turn lookups, paging, search, the thread's own prompts;
//! - `turn_reference.rs`, the turn a line says it belongs to, which history planning reads too.
//!
//! Writes are applied per thread, in order, on an internal queue: `observe` returns at once, `catch_up` rides the same queue so a live
//! append and a catch-up read can never interleave out of order, and `drain` waits for both. `stop` is the host's shutdown: it applies what
//! is already queued but cuts a catch-up short, so one big thread's catch-up cannot hold a deploy's stop.
//!
//! Every method that answers a [`Promise`] has done its synchronous part when it returns (a catch-up has its place in the thread's lane, a
//! stop refuses new work), and runs to its end whether or not the promise is awaited.
pub mod indexer;
pub mod queries;
pub mod schema;
pub mod sqlite;
pub mod testing;
pub mod turn_reference;

pub use self::indexer::IndexCursor;

use indexmap::IndexMap;
use orq_agent_host_1::agent_host::services::{EventCursor, EventPosition, EventsFromResult};
use orq_agent_host_boxes_1::agent_host::adapter::{AdapterLogger, Clock};
use orq_api_agent_chat_13::api_pkg::agent_chat::{DomainEvent, HistoryCursor, ThreadPromptEntry, ThreadSearchHit};
use rt::{LocalBoxFuture, Promise, Result};
use std::cell::RefCell;
use std::rc::Rc;

/// What [`create_thread_index`] is built from.
#[derive(Clone)]
pub struct ThreadIndexOptions {
    /// `agent_chat_index_path(appdir)`.
    pub file_path: String,
    pub logger: Rc<dyn AdapterLogger>,
    /// `None`: the real clock.
    pub clock: Option<Rc<dyn Clock>>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct IndexedThreadMeta {
    pub thread_id: String,
    pub project_path: String,
    pub title: String,
}

/// One started turn. `[first_byte, end_byte)` is the part of `events.ndjson` it owns, from its opening prompt to the next started turn's
/// first line (the latest turn's range grows with the log), so the ranges of consecutive turns meet exactly and a page of them is one read.
/// `first_seq`/`last_seq` are the seqs of that range's first and last line.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct IndexedTurn {
    pub turn_id: String,
    /// 1-based, by ORDER of started turns (`started_turns`): `/revert`'s count.
    pub ordinal: i64,
    pub user_message_id: Option<String>,
    pub requested_at: String,
    pub started_at: Option<String>,
    pub completed_at: Option<String>,
    pub first_seq: i64,
    pub last_seq: i64,
    pub first_byte: i64,
    pub end_byte: i64,
}

/// The ids [`ThreadIndex::latest_seqs`] is asked for, by the table that positions them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LatestSeqsQuery {
    pub activities: Vec<String>,
    pub messages: Vec<String>,
}

/// [`ThreadIndex::latest_seqs`]'s answer: id → seq of its latest line.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LatestSeqs {
    pub activities: IndexMap<String, i64>,
    pub messages: IndexMap<String, i64>,
}

/// Where an activity's line sits in `events.ndjson`, its LATEST write: an activity rewritten under the same id (last write wins, like
/// `read_item`) is found at its newest line, and its older lines no longer answer by seq.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct IndexedItemPosition {
    pub seq: i64,
    pub byte_offset: i64,
    pub byte_length: i64,
}

/// One message's lines: the first that named it (`first_seq`/`first_byte`) and the latest (`last_seq`: its final line once it finished
/// streaming).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SpanningMessage {
    pub message_id: String,
    pub first_seq: i64,
    pub first_byte: i64,
    pub last_seq: i64,
}

/// One page of the thread's prompts; the host adds `thread_id` and `indexed`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct IndexedPromptsPage {
    /// Newest first.
    pub prompts: Vec<ThreadPromptEntry>,
    /// The cursor of the next older page; `None` when the thread has no older prompt. A page the scan budget cut short carries one while
    /// holding fewer than `limit` prompts, even none (`queries.rs` `PROMPTS_SCAN_BUDGET`).
    pub before: Option<String>,
}

rt::string_enum! {
    /// How much of one thread's log the index holds: whether its rows are the WHOLE thread. The prompt list's gate: a page of a partly
    /// indexed thread reads exactly like the complete list, and a client keeps it as such.
    pub enum IndexCoverage {
        /// Every line up to the log's own seq is indexed.
        Complete = "complete",
        /// Not yet, and a catch-up will close the gap: the file has not opened yet, the boot sweep has not reached the thread, or its
        /// catch-up is queued or running. Ask again shortly.
        CatchingUp = "catching-up",
        /// Not, and nothing will re-read the missing lines before the host restarts: its catch-up ended short (an unreadable log, a write
        /// that failed), a live write failed after it, or the sweep never listed it.
        Behind = "behind",
        /// The index could not tell (a read failed).
        Failed = "failed",
        /// There is no usable index at all.
        Unavailable = "unavailable",
    }
}

/// [`ThreadIndex::prompt`]'s answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum IndexedPromptLookup {
    Found(IndexedPrompt),
    /// The index holds no such prompt of the thread.
    Absent,
    /// It could not read: a driver error, or no usable index.
    Failed,
}

/// The boot catch-up's walk over every log on disk, [`ThreadIndex::begin_catch_up_sweep`] to [`end`](Self::end). Dropping it does not end
/// it.
pub struct CatchUpSweep(RefCell<Option<Box<dyn FnOnce()>>>);
impl CatchUpSweep {
    /// A sweep whose first [`end`](Self::end) runs `on_end`.
    pub fn new(on_end: impl FnOnce() + 'static) -> Self {
        Self(RefCell::new(Some(Box::new(on_end))))
    }
    /// Idempotent.
    pub fn end(&self) {
        let on_end = self.0.borrow_mut().take();
        if let Some(on_end) = on_end {
            on_end();
        }
    }
}

/// One of the thread's own prompts by id, for `GET …/prompts/:messageId`: its normalised text as the index holds it, and where its line
/// sits, so the host can read the whole prompt back from the log when the index's copy may be cut.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct IndexedPrompt {
    pub message_id: String,
    /// `recallable_prompt_text` of the index's copy.
    pub text: String,
    /// The index's copy may be cut: it is `MAX_INDEXED_TEXT_CHARS` long, or one short of it (`cap_text`), so `text` may not be the whole
    /// prompt.
    pub cut: bool,
    /// The message's first line: its only one when `last_seq == line.seq`.
    pub line: IndexedItemPosition,
    /// The seq of the message's latest line.
    pub last_seq: i64,
}

/// What [`ThreadIndex::observe`] takes: what the store's append answered. `positions[i]` is `events[i]`'s line.
#[derive(Clone, Debug, Default)]
pub struct ObserveInput {
    pub meta: IndexedThreadMeta,
    pub events: Vec<Rc<DomainEvent>>,
    pub positions: Vec<EventPosition>,
}

/// The store's `read_events_from`, bound to a thread: `Rc::new(move |cursor| Box::pin(store.read_events_from(&thread_id, cursor)))`.
pub type ReadEventsFrom = Rc<dyn Fn(EventCursor) -> LocalBoxFuture<'static, Result<EventsFromResult>>>;

/// What [`ThreadIndex::catch_up`] takes.
#[derive(Clone)]
pub struct CatchUpInput {
    pub meta: IndexedThreadMeta,
    /// The log's last seq.
    pub log_seq: i64,
    pub read: ReadEventsFrom,
}

/// What [`ThreadIndex::turns_before`] is asked.
#[derive(Clone, Debug, Default)]
pub struct TurnsBeforeInput {
    pub before: Option<HistoryCursor>,
    pub before_turn: Option<IndexedTurn>,
    pub limit: i64,
}

/// What [`ThreadIndex::activity_seq_before`] is asked.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ActivitySeqBeforeInput {
    pub before_seq: i64,
    pub count: i64,
}

/// `[from_seq, to_seq)`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SeqRange {
    pub from_seq: i64,
    pub to_seq: i64,
}

/// What [`ThreadIndex::search`] is asked.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SearchInput {
    pub q: String,
    pub limit: i64,
    /// Only this project's threads.
    pub project_path: Option<String>,
}

/// What [`ThreadIndex::prompts`] is asked.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PromptsInput {
    /// A previous page's `before`.
    pub before: Option<String>,
    pub limit: i64,
}

/// The index, used as `Rc<dyn ThreadIndex>`. No method fails: a read that could not be made answers its empty fallback.
pub trait ThreadIndex {
    /// False when the driver could not be loaded or the file could not be opened/rebuilt.
    fn available(&self) -> bool;
    /// Feed appended events (with the positions the store returned). Never fails, never blocks the caller: applied in order per thread on
    /// an internal queue. Events with seq <= the thread's cursor are ignored (idempotent). A batch that does not continue the cursor (the
    /// index is behind the log, e.g. before its boot catch-up) is dropped: only `catch_up` can fill a hole.
    fn observe(&self, input: ObserveInput);
    /// Wait for every queued observe AND every catch-up to finish, a whole catch-up, however big its thread (tests; the host stops with
    /// `stop`).
    fn drain(&self) -> Promise<()>;
    /// Bring one thread's rows up to the log. `read` is the store's `read_events_from` bound to the thread; on `mismatch` the thread is
    /// re-indexed from byte 0 (rows deleted first). Chunked, with a turn of the loop yielded every 500 events. Never fails.
    fn catch_up(&self, input: CatchUpInput) -> Promise<()>;
    /// Drop the thread's rows, whatever is queued for it and any catch-up in flight for it.
    fn delete_thread(&self, thread_id: &str);
    /// How far the thread's rows go, or `None` when the index holds nothing of it.
    fn cursor(&self, thread_id: &str) -> Option<IndexCursor>;
    /// The started turn at that 1-based ordinal.
    fn turn_by_ordinal(&self, thread_id: &str, ordinal: i64) -> Option<IndexedTurn>;
    /// The started turn with that id.
    fn turn_by_id(&self, thread_id: &str, turn_id: &str) -> Option<IndexedTurn>;
    /// How many started turns the thread has.
    fn total_turns(&self, thread_id: &str) -> i64;
    /// The `limit` turns strictly older than the cursor (or than `before_turn` when the cursor is `None`; the newest `limit` turns when both
    /// are `None`), oldest first.
    fn turns_before(&self, thread_id: &str, input: TurnsBeforeInput) -> Vec<IndexedTurn>;
    /// True when no SETTLED compaction of the conversation itself (`is_settled_conversation_compaction`) lies after the turn's opening prompt
    /// (`first_seq`): a rewind to it would not cross a compaction.
    fn rewindable(&self, thread_id: &str, turn: &IndexedTurn) -> bool;
    /// The activity's latest line, or `None` when the index does not know it.
    fn item_position(&self, thread_id: &str, item_id: &str) -> Option<IndexedItemPosition>;
    /// The activity whose latest line has exactly this seq, or `None`.
    fn item_position_by_seq(&self, thread_id: &str, seq: i64) -> Option<IndexedItemPosition>;
    /// True when any indexed activity has a seq below `seq`.
    fn has_items_before(&self, thread_id: &str, seq: i64) -> bool;
    /// The seq of the activity `count` activities back from `before_seq` (exclusive, walking down), or the OLDEST indexed activity's seq
    /// when fewer than `count` precede it; `None` when none does. A `count` below 1 reads as 1.
    fn activity_seq_before(&self, thread_id: &str, input: ActivitySeqBeforeInput) -> Option<i64>;
    /// Turns whose `[first_seq, last_seq]` intersects `[from_seq, to_seq)`, in ordinal order.
    fn turns_in_seq_range(&self, thread_id: &str, input: SeqRange) -> Vec<IndexedTurn>;
    /// The turn whose range contains `seq`, the one with the greatest `first_seq <= seq` when ranges overlap. Ranges tile the log, so only
    /// rows a revert left between its survivors and the next turn fall in none; they get the nearest turn that started before them. `None`
    /// when no turn starts at or before `seq`.
    fn turn_of_seq(&self, thread_id: &str, seq: i64) -> Option<IndexedTurn>;
    /// The line at `seq` a page boundary may sit on: an activity's (latest) line, else the first line of a message. `None` for any other
    /// line.
    fn event_position_by_seq(&self, thread_id: &str, seq: i64) -> Option<IndexedItemPosition>;
    /// Every message a page boundary at `seq` would cut in two: `first_seq < seq && seq <= last_seq`, oldest first, the host moves the
    /// boundary back to the oldest one's `first_seq`.
    fn messages_spanning(&self, thread_id: &str, seq: i64) -> Vec<SpanningMessage>;
    /// The seq of the latest line of each activity and message asked for, in one read each: an activity's latest write, a message's final
    /// chunk. An id the index does not hold for the thread is absent from the answer.
    fn latest_seqs(&self, thread_id: &str, ids: &LatestSeqsQuery) -> LatestSeqs;
    /// The first line past `seq` a page boundary may sit on, the lowest activity line or message first line above it, or `None` when there is
    /// none.
    fn first_boundary_after(&self, thread_id: &str, seq: i64) -> Option<IndexedItemPosition>;
    /// The seq of the thread's latest `thread.reverted`, 0 for a thread never rewound.
    fn latest_revert_seq(&self, thread_id: &str) -> i64;
    /// The turn that names `message_id` as its opening prompt (`user_message_id`), or `None`.
    fn turn_by_prompt(&self, thread_id: &str, message_id: &str) -> Option<IndexedTurn>;
    /// Whether the thread still holds `message_id` as a user message, every one the index has taken, less those a revert dropped by the
    /// fold's own rule (`indexer.rs` `drop_reverted_user_messages`: with the turn that names or claims it, else by the fallback pass). What
    /// a history page folds of a turn-less prompt written before the latest revert (`history_block_events` in `orchestrator.rs`). False
    /// when the index cannot read.
    fn keeps_user_message(&self, thread_id: &str, message_id: &str) -> bool;
    /// Rows matching `q` across every thread, or one project's: best first, at most `limit`.
    fn search(&self, input: SearchInput) -> Vec<ThreadSearchHit>;
    /// Whether the index holds every line of the thread's log up to `log_seq`, the log's own last seq, as the host's fold has it. Waits for
    /// the observes already queued for the thread, so a live append trailing by a moment never reads as a gap, but never for a catch-up,
    /// which reads [`IndexCoverage::CatchingUp`] whatever its progress. Never fails.
    fn coverage(&self, thread_id: &str, log_seq: i64) -> Promise<IndexCoverage>;
    /// The boot catch-up starts walking every log on disk: until `end()`, a thread the index is behind on reads
    /// [`IndexCoverage::CatchingUp`], not [`IndexCoverage::Behind`], unless its own catch-up has already finished, which is what settled it.
    fn begin_catch_up_sweep(&self) -> CatchUpSweep;
    /// The thread's own prompts, newest first, the right rail's History: the parent conversation's `user` messages that
    /// `recallable_prompt_text` accepts, each with the turn it opened. At most `limit` of them (clamped to `[1,
    /// THREAD_PROMPTS_MAX_LIMIT]`), strictly older than a previous page's `before` cursor, a malformed or foreign one reads as none; a page
    /// that walked its scan budget past refused rows stops short with a cursor. Only as whole as the index is: ask `coverage` first.
    ///
    /// A revert takes its user messages by the fold's own rule (`indexer.rs` `drop_reverted_user_messages`): a steer with its turn, a
    /// prompt with the turn that claimed it, a turn-less one no retained turn claims (an idle `/goal`, a refused send) unless the fold's
    /// fallback restores it. Parity is with a fold of the whole log: the live fold counts that fallback over its retained window, and a log
    /// with no started turn at all (numbered by checkpoints) keeps none of its user messages here.
    ///
    /// `None` when the index could not read (a driver error, or none is usable).
    fn prompts(&self, thread_id: &str, input: PromptsInput) -> Option<IndexedPromptsPage>;
    /// One of those prompts by message id, or that there is none, or that it could not read.
    fn prompt(&self, thread_id: &str, message_id: &str) -> IndexedPromptLookup;
    /// The host's shutdown. At once: `available` turns false, every read answers its empty fallback, and new work is refused (`observe`,
    /// `catch_up`), but a `delete_thread` still deletes until the file closes, because no catch-up ever visits a thread whose directory is
    /// gone. Then: every observe queued before the call is still APPLIED, the orchestrator's last commits feed it, while a catch-up in
    /// flight returns at its next check (after its read, or at its next chunk boundary), its cursor left behind the log for the next boot's
    /// catch-up to finish. Once every lane has settled, the file is closed. Never fails; idempotent.
    fn stop(&self) -> Promise<()>;
    /// Close the file now: whatever is queued or in flight is dropped.
    fn close(&self);
}

/// Opens the index's file, rebuilding it when it is not one this build can use; [`create_unavailable_thread_index`] when that fails too.
pub fn create_thread_index(options: ThreadIndexOptions) -> Rc<dyn ThreadIndex> {
    todo!()
}

// The unavailable index

/// What a host without a usable index runs with: every write a no-op, every read empty. The routes turn `available() == false` into 503
/// `INDEX_UNAVAILABLE` (history, a prompt's text) and `indexed: false` (search, the prompt list).
pub fn create_unavailable_thread_index() -> Rc<dyn ThreadIndex> {
    Rc::new(UnavailableThreadIndex)
}

struct UnavailableThreadIndex;

impl ThreadIndex for UnavailableThreadIndex {
    fn available(&self) -> bool {
        false
    }
    fn observe(&self, _input: ObserveInput) {}
    fn drain(&self) -> Promise<()> {
        Promise::resolved(())
    }
    fn catch_up(&self, _input: CatchUpInput) -> Promise<()> {
        Promise::resolved(())
    }
    fn delete_thread(&self, _thread_id: &str) {}
    fn cursor(&self, _thread_id: &str) -> Option<IndexCursor> {
        None
    }
    fn turn_by_ordinal(&self, _thread_id: &str, _ordinal: i64) -> Option<IndexedTurn> {
        None
    }
    fn turn_by_id(&self, _thread_id: &str, _turn_id: &str) -> Option<IndexedTurn> {
        None
    }
    fn total_turns(&self, _thread_id: &str) -> i64 {
        0
    }
    fn turns_before(&self, _thread_id: &str, _input: TurnsBeforeInput) -> Vec<IndexedTurn> {
        Vec::new()
    }
    fn rewindable(&self, _thread_id: &str, _turn: &IndexedTurn) -> bool {
        false
    }
    fn item_position(&self, _thread_id: &str, _item_id: &str) -> Option<IndexedItemPosition> {
        None
    }
    fn item_position_by_seq(&self, _thread_id: &str, _seq: i64) -> Option<IndexedItemPosition> {
        None
    }
    fn has_items_before(&self, _thread_id: &str, _seq: i64) -> bool {
        false
    }
    fn activity_seq_before(&self, _thread_id: &str, _input: ActivitySeqBeforeInput) -> Option<i64> {
        None
    }
    fn turns_in_seq_range(&self, _thread_id: &str, _input: SeqRange) -> Vec<IndexedTurn> {
        Vec::new()
    }
    fn turn_of_seq(&self, _thread_id: &str, _seq: i64) -> Option<IndexedTurn> {
        None
    }
    fn event_position_by_seq(&self, _thread_id: &str, _seq: i64) -> Option<IndexedItemPosition> {
        None
    }
    fn messages_spanning(&self, _thread_id: &str, _seq: i64) -> Vec<SpanningMessage> {
        Vec::new()
    }
    fn latest_seqs(&self, _thread_id: &str, _ids: &LatestSeqsQuery) -> LatestSeqs {
        LatestSeqs::default()
    }
    fn first_boundary_after(&self, _thread_id: &str, _seq: i64) -> Option<IndexedItemPosition> {
        None
    }
    fn latest_revert_seq(&self, _thread_id: &str) -> i64 {
        0
    }
    fn turn_by_prompt(&self, _thread_id: &str, _message_id: &str) -> Option<IndexedTurn> {
        None
    }
    fn keeps_user_message(&self, _thread_id: &str, _message_id: &str) -> bool {
        false
    }
    fn search(&self, _input: SearchInput) -> Vec<ThreadSearchHit> {
        Vec::new()
    }
    fn coverage(&self, _thread_id: &str, _log_seq: i64) -> Promise<IndexCoverage> {
        Promise::resolved(IndexCoverage::Unavailable)
    }
    fn begin_catch_up_sweep(&self) -> CatchUpSweep {
        CatchUpSweep::new(|| {})
    }
    fn prompts(&self, _thread_id: &str, _input: PromptsInput) -> Option<IndexedPromptsPage> {
        None
    }
    fn prompt(&self, _thread_id: &str, _message_id: &str) -> IndexedPromptLookup {
        IndexedPromptLookup::Failed
    }
    fn stop(&self) -> Promise<()> {
        Promise::resolved(())
    }
    fn close(&self) {}
}
