//! Port of apps/daemon/src/agent-host/store/tool-output.ts
//!
//! A tool call's streamed output, joined from its thread's log: the answer of `GET …/items/:itemId/output` ([`ThreadItemOutputResponse`]), or
//! one window of it ([`ThreadItemOutputWindowResponse`]).
//!
//! Some output exists only as `tool.output` chunks: ingestion's §5.6 command-output buffer writes a row per flush, `payload.delta` carrying
//! the text and `payload.toolUseId` the call's item id. The snapshot cannot give them back whole (per-agent windows evict chunks, the wire
//! caps every string, history pages are slimmed), so the log is read.
//!
//! Pure over the decoded events, two ways: [`join_tool_output`] over a whole log, and [`ToolOutputJoin`] + [`next_item_write`], the same join
//! and the same call built one event at a time, which the store's cache (`tool_output_cache`) keeps and extends by the log's tail. Both take
//! the ONE step, so the cap's accounting cannot drift between them.
//!
//! It reads the RAW log, and a `thread.reverted` does not filter it: chunks written before a rewind are what the command printed, and a
//! rewind unprints nothing. The join is by call, not by stream: a file change's `file_change_output` chunks are joined as a command's
//! `command_output` are, and the reader decides what the text is.
use orq_agent_host_1::agent_host::services::EventPosition;
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    DomainEvent, ThreadItemOutputResponse, ThreadItemOutputWindowQuery, ThreadItemOutputWindowResponse,
};
use std::rc::Rc;

/// The newest write of one item in a log read forward so far.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum ItemWrite {
    /// Nothing yet.
    #[default]
    None,
    /// A message, whose body only a fold rebuilds.
    Message,
    /// An activity, with its line, which the store reads back alone, and the call it names.
    Activity { seq: i64, byte_offset: i64, byte_length: i64, tool_use_id: Option<String> },
}

/// [`ItemWrite`] after one more event, at `position` in the log: the item's write over a prefix extended by the rest is the item's write over
/// the whole log.
pub fn next_item_write(write: ItemWrite, event: &DomainEvent, item_id: &str, position: EventPosition) -> ItemWrite {
    let _ = (write, event, item_id, position);
    todo!()
}

/// The streamed output of the call `item_id` belongs to: the `payload.delta` of every `tool.output` row with that `toolUseId`, joined verbatim
/// in log order, and `complete` once a `tool.completed` row of the call exists. Past `THREAD_ITEM_OUTPUT_MAX_BYTES` of UTF-8 the join stops on
/// a character boundary and says `truncated`; the scan still runs to the end for the completion. `None` when the item names no call.
pub fn join_tool_output(events: &[Rc<DomainEvent>], item_id: &str) -> Option<ThreadItemOutputResponse> {
    let _ = (events, item_id);
    todo!()
}

/// One window of a whole join: the answer of a store that keeps no cache (the orchestrator's fallback).
pub fn tool_output_window(joined: &ThreadItemOutputResponse, query: ThreadItemOutputWindowQuery) -> ThreadItemOutputWindowResponse {
    let _ = (joined, query);
    todo!()
}

/// A join's running counts: `bytes` is the counter the cap is decided on.
#[derive(Clone, Copy, Debug, Default)]
#[allow(dead_code)]
struct JoinCounters {
    bytes: usize,
    complete: bool,
    truncated: bool,
}

/// The join of ONE call, built one event at a time: [`join_tool_output`]'s output for that call over the events pushed so far, kept as its
/// UTF-8 bytes so a window is a slice.
///
/// Keyed by call, never by item: which call an item names is its own question ([`next_item_write`]), so an item re-pointed at another call,
/// or first seen in a log's tail, never makes a join rebuild; the other call's join is a join of its own.
#[derive(Clone, Debug)]
pub struct ToolOutputJoin {
    tool_use_id: String,
    buffer: Vec<u8>,
    counters: JoinCounters,
}

impl ToolOutputJoin {
    /// An empty join of the call.
    pub fn new(tool_use_id: impl Into<String>) -> Self {
        Self { tool_use_id: tool_use_id.into(), buffer: Vec::new(), counters: JoinCounters::default() }
    }
    /// The call.
    pub fn tool_use_id(&self) -> &str {
        &self.tool_use_id
    }
    /// One more event of the log.
    pub fn push(&mut self, event: &DomainEvent) {
        let _ = event;
        todo!()
    }
    /// A `tool.completed` row of the call was pushed.
    pub fn complete(&self) -> bool {
        self.counters.complete
    }
    /// The join passed the cap.
    pub fn truncated(&self) -> bool {
        self.counters.truncated
    }
    /// The bytes this join holds in memory, its buffer grown ahead of its text, for the cache's budget.
    pub fn capacity(&self) -> usize {
        self.buffer.capacity()
    }
    /// The window of the join a query asks for.
    pub fn window(&self, query: ThreadItemOutputWindowQuery) -> ThreadItemOutputWindowResponse {
        let _ = query;
        todo!()
    }
}
