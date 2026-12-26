//! Port of apps/daemon/src/agent-host/index/indexer.ts
//!
//! Agent host, the thread index's writer: domain events → rows (design 2026-09-23 "thread index and lazy boot", §C "Maintenance").
//!
//! Per thread it keeps a tiny TURN fold (`apply_turn_event`, the turn half of the shared fold, so turn rows and their ordinals can never
//! disagree with what the host's own fold and `/revert` count) plus the byte range each started turn owns in `events.ndjson`. Everything a
//! batch changes is written in ONE transaction together with the thread's cursor, so the rows are always exactly "the log up to
//! `threads.last_seq`" (invariant 4).
//!
//! **Byte ranges tile the log.** A started turn owns everything from its opening prompt up to the first event of the next started turn; the
//! latest one grows with every event. Two rules make that true on real logs:
//! - a turn STARTS at the user message that opened it (`Turn::user_message_id`), which the orchestrator appends just BEFORE
//!   `thread.turn-start-requested` , and which a replayed history turn emits long before its row, since that row is only minted at the
//!   turn's end. Anchoring at the creating event instead cut every page's first prompt, and all of a replayed turn;
//! - a turn does NOT stop at its settling `thread.session-set`: the turn-end checkpoint, its capture outcome and the post-turn context
//!   reading are appended after it, and belong to it. A turn that never started (a send the provider refused) leaves its rows with the turn
//!   before it.
//!
//! So a page of consecutive turns is one contiguous read, and consecutive pages meet. One exception makes neighbours OVERLAP: an event that
//! names an earlier turn after the next one began, a slow turn-end capture, say, still extends that turn's range, so its page holds its own
//! diff card (the reader dedupes by item id). A `thread.reverted` closes every range: the surviving turns keep the bytes they had before
//! the first removed turn's first line, a range a late event stretched over the removed turns is clipped there (`clip_at_cut`), and are
//! sealed: nothing, not even a late event naming them, extends a range across a revert, because folding a slice that holds the revert
//! re-applies it against the slice's own, shorter turn list. The reverted turns' bytes and the revert itself belong to nobody, and nothing
//! grows until the next turn starts. Their rows are truncated from the first removed turn's first line on, but the user messages, which a
//! revert judges by the fold's own rule instead (`drop_reverted_user_messages`), so the prompt list drops what the timeline drops.
//!
//! Messages are indexed when they finish (`streaming: false`), with the fold's own text rule; activities on every write (last write wins,
//! like `read_item`), and a compaction marker of the conversation itself also leaves a `markers` row, its kind the marker's phase, by the
//! rule the UI and the MCP share (`@orquester/api` `compaction.rs`): a `context-compaction` row or the legacy `thread.state.changed {state:
//! "compacted"}`, never a subagent's own.
//!
//! **What survives losing the memory.** A thread's memory is dropped by a host restart, by a driver error (the batch rolled back; the
//! thread reloads from its rows and a catch-up re-feeds the rest from the cursor) and by the LRU (`MAX_RESIDENT_THREADS`; quiet threads
//! only, `is_quiescent`). So everything a LATER event can still need is persisted with the cursor, in the same transaction, the reload then
//! continues exactly where the rows say the log was:
//! - started turns are their `turns` rows; the open turn and the revert seal are `threads.open_turn_id` and `threads.revert_seq`;
//! - a turn requested but not started yet has no provider id, so no `turns` row can hold it (`turn_id` is NOT NULL): it rides
//!   `threads.inflight` with its position among the started turns and the range anchored at its prompt, together with every prompt no turn
//!   has claimed yet. Without them the `thread.session-set {running}` that adopts it after a loss found no pending row, the fold minted a
//!   new turn AT the adoption, no prompt, its range opening at the session-set line, and the previous turn's range swallowed the prompt. A
//!   turn that settled without ever starting is not kept: the fold never adopts it, and ordinals and ranges count started turns only, so
//!   dropping it moves neither.
//!
//! Not persisted: a message's streamed text (`streams`). Its `message_docs` row, its span, is written at its first chunk, so a message
//! streaming across a loss keeps its span; but the text accumulated before the loss is missing from its search row, a known gap of a
//! disposable cache, which a rebuild from the log repairs. The LRU never drops a thread mid-stream; only a restart or a failed write does.
//! Nor a row's `last_reference` (see there).
use super::IndexedThreadMeta;
use super::sqlite::SqliteDatabase;
use orq_agent_host_1::agent_host::services::EventPosition;
use orq_agent_host_boxes_1::agent_host::adapter::{AdapterLogger, Clock};
use orq_api_agent_chat_13::api_pkg::agent_chat::DomainEvent;
use rt::Result;
use std::rc::Rc;

/// The longest text one FTS row indexes (UTF-16 units); a longer body is indexed by its head.
pub const MAX_INDEXED_TEXT_CHARS: usize = 131_072;

/// Where one thread's rows end: "the log up to `last_seq`", `last_byte` bytes of it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct IndexCursor {
    pub last_seq: i64,
    pub last_byte: i64,
}

/// What [`create_thread_indexer`] is built from.
#[derive(Clone)]
pub struct ThreadIndexerInput {
    pub db: SqliteDatabase,
    pub logger: Rc<dyn AdapterLogger>,
    pub clock: Rc<dyn Clock>,
}

/// The index's writer. Its statements and the resident threads' memory sit beside these fields, behind `RefCell`s.
pub struct ThreadIndexer {
    db: SqliteDatabase,
    logger: Rc<dyn AdapterLogger>,
    clock: Rc<dyn Clock>,
}

/// Prepares every statement; fails when the file does not fit them.
pub fn create_thread_indexer(input: ThreadIndexerInput) -> Result<ThreadIndexer> {
    todo!()
}

impl ThreadIndexer {
    /// Apply one batch in one transaction. Fails on a driver error, after which nothing of the batch is stored and the thread is reloaded
    /// from its rows.
    pub fn apply_batch(&self, meta: &IndexedThreadMeta, events: &[Rc<DomainEvent>], positions: &[EventPosition]) -> Result<()> {
        todo!()
    }
    /// The thread's cursor, or `None` when the index holds nothing of it.
    pub fn cursor(&self, thread_id: &str) -> Result<Option<IndexCursor>> {
        todo!()
    }
    /// Delete every row of the thread and forget its memory.
    pub fn reset_thread(&self, thread_id: &str) -> Result<()> {
        todo!()
    }
}
