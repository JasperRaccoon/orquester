//! Agent host, the thread index.
//!
//! One host-wide SQLite file of rows DERIVED from the per-thread logs: turn boundaries with the byte range each turn owns, activity
//! positions, markers and full text. It serves paged history and cross-thread search. It is a cache: deleted and rebuilt on
//! any doubt, written strictly after the log, and never on the readiness path.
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

use self::indexer::{ThreadIndexer, ThreadIndexerInput, create_thread_indexer};
use self::queries::{ThreadIndexQueries, create_thread_index_queries};
use self::sqlite::{
    DEFAULT_SQLITE_DRIVER, DEFAULT_SQLITE_DRIVER_ERROR, OpenIndexFileInput, SqliteDatabase, describe_error, open_index_file, remove_index_files,
};
use indexmap::{IndexMap, IndexSet};
use orq_agent_host_1::agent_host::services::{EventCursor, EventPosition, EventsFromResult};
use orq_agent_host_boxes_1::agent_host::adapter::{AdapterLogger, Clock};
use orq_agent_host_orchestration_2::agent_host::orchestration::runtime_seams::system_clock;
use orq_api_agent_chat_13::api_pkg::agent_chat::{DomainEvent, HistoryCursor, ThreadPromptEntry, ThreadSearchHit};
use rt::{Error, LocalBoxFuture, Promise, Result};
use serde_json::json;
use std::cell::{Cell, RefCell};
use std::future::Future;
use std::rc::Rc;

/// Events applied per transaction during a catch-up, with a loop yield between.
const INDEX_CATCH_UP_CHUNK: usize = 500;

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
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SearchInput {
    pub q: String,
    /// Clamped to `[1, THREAD_SEARCH_MAX_RESULTS]`; the maximum when it is not finite.
    pub limit: f64,
    /// Only this project's threads.
    pub project_path: Option<String>,
}

/// What [`ThreadIndex::prompts`] is asked.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PromptsInput {
    /// A previous page's `before`.
    pub before: Option<String>,
    /// Clamped to `[1, THREAD_PROMPTS_MAX_LIMIT]`; `THREAD_PROMPTS_DEFAULT_LIMIT` when it is not finite.
    pub limit: f64,
}

/// The index, used as `Rc<dyn ThreadIndex>`. No method fails: a read that could not be made answers its empty fallback.
pub trait ThreadIndex {
    /// False when the driver could not be loaded or the file could not be opened/rebuilt.
    fn available(&self) -> bool;
    /// How many reads have failed so far. A failed read answers the same empty fallback as "none", so a caller for whom the two differ
    /// compares this before and after its reads.
    fn read_failures(&self) -> u64;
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
    let ThreadIndexOptions { file_path, logger, clock } = options;
    let clock = clock.unwrap_or_else(system_clock);
    let Some(driver) = &DEFAULT_SQLITE_DRIVER else {
        logger.warn(
            "agent-host: thread index disabled — the SQLite driver is unavailable",
            Some(json!({ "error": DEFAULT_SQLITE_DRIVER_ERROR }).into()),
        );
        return create_unavailable_thread_index();
    };

    // A file can pass every open-time check and still not fit this build's statements (a column this build added under the same version):
    // that is a schema mismatch too, so it is deleted and rebuilt, once.
    for attempt in 0..2 {
        let input = OpenIndexFileInput { file_path: &file_path, driver, logger: &*logger };
        let Some(opened) = open_index_file(input) else {
            return create_unavailable_thread_index();
        };
        let db = opened.db;
        let input = ThreadIndexerInput { db: db.clone(), logger: logger.clone(), clock: clock.clone() };
        let prepared = create_thread_indexer(input).and_then(|indexer| Ok((indexer, create_thread_index_queries(&db)?)));
        let (indexer, queries) = match prepared {
            Ok(prepared) => prepared,
            Err(error) => {
                close_quietly(&db);
                if attempt == 0 {
                    logger.warn(
                        "agent-host: thread index does not fit this build; deleting and rebuilding it",
                        Some(json!({ "filePath": file_path, "error": describe_error(&error) }).into()),
                    );
                    if let Err(remove_error) = remove_index_files(&file_path) {
                        logger.warn(
                            "agent-host: thread index could not be deleted; running without it",
                            Some(json!({ "error": describe_error(&remove_error) }).into()),
                        );
                        return create_unavailable_thread_index();
                    }
                    continue;
                }
                logger.warn(
                    "agent-host: thread index could not prepare its statements; running without it",
                    Some(json!({ "error": describe_error(&error) }).into()),
                );
                return create_unavailable_thread_index();
            }
        };
        if opened.rebuilt || attempt > 0 {
            logger.info(
                "agent-host: thread index recreated empty; threads are re-indexed by catch-up",
                Some(json!({ "filePath": file_path }).into()),
            );
        }
        return Rc::new(OpenThreadIndex(Rc::new(OpenIndex {
            db,
            indexer,
            queries,
            logger,
            open: Cell::new(true),
            stopping: Cell::new(false),
            stopped: RefCell::default(),
            lanes: RefCell::default(),
            failing: RefCell::default(),
            catch_ups_in_flight: RefCell::default(),
            caught_up: RefCell::default(),
            sweeps: Rc::default(),
            read_failures: Cell::new(0),
        })));
    }
    create_unavailable_thread_index()
}

// The open index

/// One thread's writes, in order.
struct Lane {
    tail: RefCell<Promise<()>>,
    /// Observed batches not applied yet; one queued flush applies them all.
    pending: RefCell<Vec<ObserveInput>>,
    flush_queued: Cell<bool>,
    /// Bumped by `delete_thread`: a catch-up in flight for an older one stops.
    generation: Cell<i64>,
}

struct OpenIndex {
    db: SqliteDatabase,
    indexer: ThreadIndexer,
    queries: ThreadIndexQueries,
    logger: Rc<dyn AdapterLogger>,
    /// The file is open: queued work may still be applied.
    open: Cell<bool>,
    /// `stop` was called: nothing new is accepted, nothing is read.
    stopping: Cell<bool>,
    stopped: RefCell<Option<Promise<()>>>,
    lanes: RefCell<IndexMap<String, Rc<Lane>>>,
    /// Threads whose last write failed: logged once until one succeeds.
    failing: RefCell<IndexSet<String>>,
    /// Catch-ups queued or running, per thread: from `catch_up` until it settles.
    catch_ups_in_flight: RefCell<IndexMap<String, i64>>,
    /// Threads whose catch-up has settled, whatever it reached.
    caught_up: RefCell<IndexSet<String>>,
    /// Boot catch-up sweeps under way (`begin_catch_up_sweep`).
    sweeps: Rc<Cell<i64>>,
    /// [`ThreadIndex::read_failures`].
    read_failures: Cell<u64>,
}

impl OpenIndex {
    /// New work and reads: only while open and not stopping.
    fn serving(&self) -> bool {
        self.open.get() && !self.stopping.get()
    }

    fn lane_of(&self, thread_id: &str) -> Rc<Lane> {
        let mut lanes = self.lanes.borrow_mut();
        let lane = lanes.entry(thread_id.to_owned()).or_insert_with(|| {
            Rc::new(Lane {
                tail: RefCell::new(Promise::resolved(())),
                pending: RefCell::default(),
                flush_queued: Cell::new(false),
                generation: Cell::new(0),
            })
        });
        lane.clone()
    }

    fn enqueue(&self, lane: &Lane, task: impl Future<Output = Result<()>> + 'static) -> Promise<()> {
        let (tail, logger) = (lane.tail.borrow().clone(), self.logger.clone());
        let run = rt::spawn(async move {
            // `tail.then(task)`: never in the caller's own step, whatever the tail's state.
            rt::promise::tick().await;
            tail.await;
            if let Err(error) = task.await {
                logger.warn("agent-host: thread index task failed", Some(json!({ "error": describe_error(&error) }).into()));
            }
        });
        lane.tail.replace(run.clone());
        run
    }

    /// Apply one batch; a failure is logged, never returned, and never sticks.
    fn apply(&self, meta: &IndexedThreadMeta, events: &[Rc<DomainEvent>], positions: &[EventPosition]) {
        match self.indexer.apply_batch(meta, events, positions) {
            Ok(()) => {
                self.failing.borrow_mut().shift_remove(&meta.thread_id);
            }
            // The transaction rolled back and the thread reloads from its rows, so the next batch starts clean: it finds a hole only
            // catch-up fills.
            Err(error) => {
                if self.failing.borrow_mut().insert(meta.thread_id.clone()) {
                    self.logger.warn(
                        "agent-host: thread index write failed",
                        Some(json!({ "threadId": meta.thread_id, "error": describe_error(&error) }).into()),
                    );
                }
            }
        }
    }

    fn flush(&self, lane: &Lane) {
        lane.flush_queued.set(false);
        let batches = lane.pending.take();
        // Consecutive observes become ONE transaction; the newest meta wins.
        let Some(newest) = batches.last().filter(|_| self.open.get()) else {
            return;
        };
        let meta = newest.meta.clone();
        let mut events = Vec::new();
        let mut positions = Vec::new();
        for batch in batches {
            events.extend(batch.events);
            positions.extend(batch.positions);
        }
        self.apply(&meta, &events, &positions);
    }

    async fn run_catch_up(&self, lane: &Lane, generation: i64, request: CatchUpInput) -> Result<()> {
        let CatchUpInput { meta, log_seq, read } = request;
        // A stop ends the catch-up here too: the rest of the log waits for the next boot's catch-up, which starts from the cursor this one
        // leaves.
        let current = || self.serving() && lane.generation.get() == generation;
        let mut reindexed = false;
        // Bounded: every round either advances the cursor or returns.
        for _round in 0..1_000 {
            if !current() {
                break;
            }
            let cursor = self.indexer.cursor(&meta.thread_id)?.unwrap_or_default();
            if cursor.last_seq == log_seq {
                return Ok(());
            }
            // Behind: read the missing tail. Ahead: `log_seq` may simply predate a live append, or the log was rewritten; the read tells
            // which.
            let tail = read(EventCursor { byte_offset: cursor.last_byte, after_seq: cursor.last_seq }).await?;
            if !current() {
                return Ok(());
            }
            if tail.mismatch {
                if reindexed || (cursor.last_seq == 0 && cursor.last_byte == 0) {
                    self.logger.warn(
                        "agent-host: thread index cannot read this thread's log from its start",
                        Some(json!({ "threadId": meta.thread_id }).into()),
                    );
                    return Ok(());
                }
                self.logger.info(
                    "agent-host: thread log no longer matches its index; re-indexing it",
                    Some(json!({ "threadId": meta.thread_id, "indexedSeq": cursor.last_seq }).into()),
                );
                self.indexer.reset_thread(&meta.thread_id)?;
                reindexed = true;
                continue;
            }
            if tail.events.is_empty() {
                return Ok(());
            }
            let chunk = |start: usize, len: usize| start.min(len)..(start + INDEX_CATCH_UP_CHUNK).min(len);
            for start in (0..tail.events.len()).step_by(INDEX_CATCH_UP_CHUNK) {
                if start > 0 {
                    // `setImmediate`.
                    rt::promise::tick().await;
                    if !current() {
                        return Ok(());
                    }
                }
                self.apply(&meta, &tail.events[chunk(start, tail.events.len())], &tail.positions[chunk(start, tail.positions.len())]);
            }
            let after = self.indexer.cursor(&meta.thread_id)?;
            let Some(after) = after.filter(|after| after.last_seq > cursor.last_seq && !tail.truncated) else {
                // No progress (a write failed, a malformed line): the next boot retries.
                return Ok(());
            };
            if after.last_seq >= log_seq {
                return Ok(());
            }
        }
        Ok(())
    }

    /// Until no lane's tail moves: tasks queued by tasks are waited for too.
    async fn settle_lanes(&self) {
        let tails_now = || -> Vec<Promise<()>> { self.lanes.borrow().values().map(|lane| lane.tail.borrow().clone()).collect() };
        loop {
            let tails = tails_now();
            // An `await` gives way even when there is nothing to wait for.
            rt::promise::tick().await;
            for tail in &tails {
                tail.clone().await;
            }
            let now = tails_now();
            if now.len() == tails.len() && now.iter().zip(&tails).all(|(now, tail)| now.ptr_eq(tail)) {
                return;
            }
        }
    }

    fn close(&self) {
        if !self.open.replace(false) {
            return;
        }
        for lane in self.lanes.borrow().values() {
            lane.pending.borrow_mut().clear();
        }
        close_quietly(&self.db);
    }

    /// `query`'s answer, or `None` when the index does not serve or the read failed.
    fn read<T>(&self, query: impl FnOnce() -> Result<T>) -> Option<T> {
        if !self.serving() {
            return None;
        }
        match query() {
            Ok(answer) => Some(answer),
            Err(error) => {
                self.read_failures.set(self.read_failures.get() + 1);
                self.read_failed(&error);
                None
            }
        }
    }

    fn read_failed(&self, error: &Error) {
        self.logger.warn("agent-host: thread index read failed", Some(json!({ "error": describe_error(error) }).into()));
    }

    fn catching_up(&self, thread_id: &str) -> bool {
        self.catch_ups_in_flight.borrow().get(thread_id).is_some_and(|count| *count > 0)
    }

    async fn coverage(&self, thread_id: &str, log_seq: i64) -> IndexCoverage {
        let settled = || {
            if !self.serving() {
                return Some(IndexCoverage::Unavailable);
            }
            self.catching_up(thread_id).then_some(IndexCoverage::CatchingUp)
        };
        if let Some(early) = settled() {
            return early;
        }
        // Only flushes of live observes are queued on the lane (no catch-up is): wait for them, so an append that trails the log by a moment
        // counts.
        let lane = self.lanes.borrow().get(thread_id).cloned();
        if let Some(lane) = lane {
            let tail = lane.tail.borrow().clone();
            tail.await;
        }
        if let Some(late) = settled() {
            return late;
        }
        let cursor = match self.indexer.cursor(thread_id) {
            Ok(cursor) => cursor,
            Err(error) => {
                self.read_failed(&error);
                return IndexCoverage::Failed;
            }
        };
        if cursor.map_or(0, |cursor| cursor.last_seq) >= log_seq {
            return IndexCoverage::Complete;
        }
        if self.sweeps.get() > 0 && !self.caught_up.borrow().contains(thread_id) { IndexCoverage::CatchingUp } else { IndexCoverage::Behind }
    }
}

/// The index over an open file.
struct OpenThreadIndex(Rc<OpenIndex>);

impl ThreadIndex for OpenThreadIndex {
    fn available(&self) -> bool {
        self.0.serving()
    }
    fn read_failures(&self) -> u64 {
        self.0.read_failures.get()
    }
    fn observe(&self, input: ObserveInput) {
        let this = &self.0;
        if !this.serving() {
            return;
        }
        let lane = this.lane_of(&input.meta.thread_id);
        lane.pending.borrow_mut().push(input);
        if !lane.flush_queued.replace(true) {
            let (index, queued) = (this.clone(), lane.clone());
            this.enqueue(&lane, async move {
                index.flush(&queued);
                Ok(())
            })
            .detach();
        }
    }
    fn drain(&self) -> Promise<()> {
        let this = self.0.clone();
        rt::spawn(async move { this.settle_lanes().await })
    }
    fn catch_up(&self, input: CatchUpInput) -> Promise<()> {
        let this = self.0.clone();
        if !this.serving() {
            return Promise::resolved(());
        }
        let thread_id = input.meta.thread_id.clone();
        let lane = this.lane_of(&thread_id);
        let generation = lane.generation.get();
        // Catching up from the moment it is queued: a read that waited for it would wait out a whole thread's log.
        *this.catch_ups_in_flight.borrow_mut().entry(thread_id.clone()).or_insert(0) += 1;
        let (index, queued) = (this.clone(), lane.clone());
        let run = this.enqueue(&lane, async move { index.run_catch_up(&queued, generation, input).await });
        rt::spawn(async move {
            run.await;
            {
                let mut in_flight = this.catch_ups_in_flight.borrow_mut();
                let left = in_flight.get(&thread_id).copied().unwrap_or(1) - 1;
                if left > 0 {
                    in_flight.insert(thread_id.clone(), left);
                } else {
                    in_flight.shift_remove(&thread_id);
                }
            }
            this.caught_up.borrow_mut().insert(thread_id);
        })
    }
    fn delete_thread(&self, thread_id: &str) {
        let this = &self.0;
        if !this.open.get() {
            return;
        }
        if let Some(lane) = this.lanes.borrow().get(thread_id) {
            lane.generation.set(lane.generation.get() + 1);
            lane.pending.borrow_mut().clear();
        }
        if let Err(error) = this.indexer.reset_thread(thread_id) {
            this.logger.warn(
                "agent-host: thread index could not delete a thread",
                Some(json!({ "threadId": thread_id, "error": describe_error(&error) }).into()),
            );
        }
    }
    fn cursor(&self, thread_id: &str) -> Option<IndexCursor> {
        self.0.read(|| self.0.indexer.cursor(thread_id)).flatten()
    }
    fn turn_by_ordinal(&self, thread_id: &str, ordinal: i64) -> Option<IndexedTurn> {
        self.0.read(|| self.0.queries.turn_by_ordinal(thread_id, ordinal)).flatten()
    }
    fn turn_by_id(&self, thread_id: &str, turn_id: &str) -> Option<IndexedTurn> {
        self.0.read(|| self.0.queries.turn_by_id(thread_id, turn_id)).flatten()
    }
    fn total_turns(&self, thread_id: &str) -> i64 {
        self.0.read(|| self.0.queries.total_turns(thread_id)).unwrap_or_default()
    }
    fn turns_before(&self, thread_id: &str, input: TurnsBeforeInput) -> Vec<IndexedTurn> {
        self.0.read(|| self.0.queries.turns_before(thread_id, input)).unwrap_or_default()
    }
    fn rewindable(&self, thread_id: &str, turn: &IndexedTurn) -> bool {
        self.0.read(|| self.0.queries.rewindable(thread_id, turn)).unwrap_or_default()
    }
    fn item_position(&self, thread_id: &str, item_id: &str) -> Option<IndexedItemPosition> {
        self.0.read(|| self.0.queries.item_position(thread_id, item_id)).flatten()
    }
    fn item_position_by_seq(&self, thread_id: &str, seq: i64) -> Option<IndexedItemPosition> {
        self.0.read(|| self.0.queries.item_position_by_seq(thread_id, seq)).flatten()
    }
    fn has_items_before(&self, thread_id: &str, seq: i64) -> bool {
        self.0.read(|| self.0.queries.has_items_before(thread_id, seq)).unwrap_or_default()
    }
    fn activity_seq_before(&self, thread_id: &str, input: ActivitySeqBeforeInput) -> Option<i64> {
        self.0.read(|| self.0.queries.activity_seq_before(thread_id, input)).flatten()
    }
    fn turns_in_seq_range(&self, thread_id: &str, input: SeqRange) -> Vec<IndexedTurn> {
        self.0.read(|| self.0.queries.turns_in_seq_range(thread_id, input)).unwrap_or_default()
    }
    fn turn_of_seq(&self, thread_id: &str, seq: i64) -> Option<IndexedTurn> {
        self.0.read(|| self.0.queries.turn_of_seq(thread_id, seq)).flatten()
    }
    fn event_position_by_seq(&self, thread_id: &str, seq: i64) -> Option<IndexedItemPosition> {
        self.0.read(|| self.0.queries.event_position_by_seq(thread_id, seq)).flatten()
    }
    fn messages_spanning(&self, thread_id: &str, seq: i64) -> Vec<SpanningMessage> {
        self.0.read(|| self.0.queries.messages_spanning(thread_id, seq)).unwrap_or_default()
    }
    fn latest_seqs(&self, thread_id: &str, ids: &LatestSeqsQuery) -> LatestSeqs {
        self.0.read(|| self.0.queries.latest_seqs(thread_id, ids)).unwrap_or_default()
    }
    fn first_boundary_after(&self, thread_id: &str, seq: i64) -> Option<IndexedItemPosition> {
        self.0.read(|| self.0.queries.first_boundary_after(thread_id, seq)).flatten()
    }
    fn latest_revert_seq(&self, thread_id: &str) -> i64 {
        self.0.read(|| self.0.queries.latest_revert_seq(thread_id)).unwrap_or_default()
    }
    fn turn_by_prompt(&self, thread_id: &str, message_id: &str) -> Option<IndexedTurn> {
        self.0.read(|| self.0.queries.turn_by_prompt(thread_id, message_id)).flatten()
    }
    fn keeps_user_message(&self, thread_id: &str, message_id: &str) -> bool {
        self.0.read(|| self.0.queries.keeps_user_message(thread_id, message_id)).unwrap_or_default()
    }
    fn search(&self, input: SearchInput) -> Vec<ThreadSearchHit> {
        self.0.read(|| self.0.queries.search(input)).unwrap_or_default()
    }
    fn coverage(&self, thread_id: &str, log_seq: i64) -> Promise<IndexCoverage> {
        let (this, thread_id) = (self.0.clone(), thread_id.to_owned());
        rt::spawn(async move { this.coverage(&thread_id, log_seq).await })
    }
    fn begin_catch_up_sweep(&self) -> CatchUpSweep {
        let sweeps = self.0.sweeps.clone();
        sweeps.set(sweeps.get() + 1);
        CatchUpSweep::new(move || sweeps.set(sweeps.get() - 1))
    }
    // `None` on a failed read, never an empty page: the client takes an empty page for "this thread has no prompts".
    fn prompts(&self, thread_id: &str, input: PromptsInput) -> Option<IndexedPromptsPage> {
        self.0.read(|| self.0.queries.prompts(thread_id, input))
    }
    fn prompt(&self, thread_id: &str, message_id: &str) -> IndexedPromptLookup {
        match self.0.read(|| self.0.queries.prompt(thread_id, message_id)) {
            None => IndexedPromptLookup::Failed,
            Some(None) => IndexedPromptLookup::Absent,
            Some(Some(prompt)) => IndexedPromptLookup::Found(prompt),
        }
    }
    fn stop(&self) -> Promise<()> {
        let stopped = self.0.stopped.borrow().clone();
        if let Some(stopped) = stopped {
            return stopped;
        }
        self.0.stopping.set(true);
        let this = self.0.clone();
        let stopped = rt::spawn(async move {
            // Observes queued before the stop apply (`flush` needs only an open file); a catch-up returns at its next `current()`.
            this.settle_lanes().await;
            this.close();
        });
        self.0.stopped.replace(Some(stopped.clone()));
        stopped
    }
    fn close(&self) {
        self.0.close();
    }
}

fn close_quietly(db: &SqliteDatabase) {
    // Nothing left to do with it.
    let _ = db.close();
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
    fn read_failures(&self) -> u64 {
        0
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

#[cfg(test)]
#[path = "index_test.rs"]
mod index_test;
