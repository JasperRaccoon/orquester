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
    DomainEvent, DomainEventBody, THREAD_ITEM_OUTPUT_MAX_BYTES, THREAD_ITEM_OUTPUT_WINDOW_DEFAULT_BYTES, THREAD_ITEM_OUTPUT_WINDOW_MAX_BYTES,
    ThreadItemOutputResponse, ThreadItemOutputWindowQuery, ThreadItemOutputWindowResponse, utf8_sequence_length,
};
use serde_json::Value;
use std::rc::Rc;

/// A write's `payload.toolUseId` when it names a call: a non-empty string.
fn tool_use_id_of(payload: &Value) -> Option<&str> {
    payload.as_object()?.get("toolUseId")?.as_str().filter(|id| !id.is_empty())
}

/// The call an item belongs to: its NEWEST write's `payload.toolUseId`, as `read_item` reads the newest write as the item. `None` for a
/// message, for a row that names no call, and for an id the log never wrote.
fn call_of<'a>(events: &'a [Rc<DomainEvent>], item_id: &str) -> Option<&'a str> {
    for event in events.iter().rev() {
        match &event.body {
            DomainEventBody::ThreadActivityAppended(payload) if payload.activity.id == item_id => {
                return tool_use_id_of(&payload.activity.payload);
            }
            DomainEventBody::ThreadMessageSent(payload) if payload.message_id == item_id => return None,
            _ => {}
        }
    }
    None
}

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
    match &event.body {
        DomainEventBody::ThreadActivityAppended(payload) if payload.activity.id == item_id => ItemWrite::Activity {
            seq: event.seq,
            byte_offset: position.byte_offset,
            byte_length: position.byte_length,
            tool_use_id: tool_use_id_of(&payload.activity.payload).map(str::to_owned),
        },
        DomainEventBody::ThreadMessageSent(payload) if payload.message_id == item_id => ItemWrite::Message,
        _ => write,
    }
}

/// The longest head of `text` whose UTF-8 fits `budget` bytes, in whole code points.
fn utf8_head(text: &str, budget: usize) -> &str {
    &text[..text.floor_char_boundary(budget)]
}

/// One event's part in the join of `tool_use_id`: the text it appends, cut on a character boundary when it crosses `max_bytes`, or `None`. A
/// completion sets `complete`; nothing is appended once the join is `truncated`, but the scan goes on so a completion after the cut is still
/// reported.
fn join_step<'a>(counters: &mut JoinCounters, event: &'a DomainEvent, tool_use_id: &str, max_bytes: usize) -> Option<&'a str> {
    let DomainEventBody::ThreadActivityAppended(appended) = &event.body else { return None };
    let activity = &appended.activity;
    let payload = activity.payload.as_object()?;
    if payload.get("toolUseId").and_then(Value::as_str) != Some(tool_use_id) {
        return None;
    }
    if activity.activity_kind == "tool.completed" {
        counters.complete = true;
        return None;
    }
    if activity.activity_kind != "tool.output" || counters.truncated {
        return None;
    }
    let delta = payload.get("delta")?.as_str()?;
    if counters.bytes + delta.len() <= max_bytes {
        counters.bytes += delta.len();
        return Some(delta);
    }
    counters.truncated = true;
    Some(utf8_head(delta, max_bytes - counters.bytes))
}

/// The streamed output of the call `item_id` belongs to: the `payload.delta` of every `tool.output` row with that `toolUseId`, joined verbatim
/// in log order, and `complete` once a `tool.completed` row of the call exists. Past `THREAD_ITEM_OUTPUT_MAX_BYTES` of UTF-8 the join stops on
/// a character boundary and says `truncated`; the scan still runs to the end for the completion. `None` when the item names no call.
pub fn join_tool_output(events: &[Rc<DomainEvent>], item_id: &str) -> Option<ThreadItemOutputResponse> {
    let tool_use_id = call_of(events, item_id)?;
    let mut counters = JoinCounters::default();
    let mut output = String::new();
    for event in events {
        if let Some(piece) = join_step(&mut counters, event, tool_use_id, THREAD_ITEM_OUTPUT_MAX_BYTES) {
            output.push_str(piece);
        }
    }
    Some(ThreadItemOutputResponse {
        tool_use_id: tool_use_id.to_owned(),
        output,
        complete: counters.complete,
        truncated: counters.truncated,
    })
}

/// One window of UTF-8 `bytes`: from `offset`, clamped to the end, then moved back to the lead byte of the character it falls in (at most 3
/// bytes), to the end of the most whole characters that fit in `max_bytes`, and always at least one, so paging through `end` advances
/// whatever `max_bytes` is. At (or past) the end the window is empty. The MCP's `read_tool_output` windows a whole text by the same rule, so a
/// page is the same bytes whichever side cut it.
fn utf8_window(bytes: &[u8], offset: usize, max_bytes: usize) -> (usize, usize) {
    let total = bytes.len();
    let at = offset.min(total);
    let mut start = at;
    // A continuation byte is 10xxxxxx, and a character's lead byte is at most 3 bytes before any of them.
    while start > 0 && start < total && at - start < 3 && bytes[start] & 0xc0 == 0x80 {
        start -= 1;
    }
    let mut end = start;
    while end < total {
        let size = utf8_sequence_length(bytes[end]).min(total - end);
        if end > start && end + size - start > max_bytes {
            break;
        }
        end += size;
    }
    (start, end)
}

/// The window of a join's `bytes` a query asks for: `offset` from 0 (the start when absent), `maxBytes` clamped to
/// `[1, THREAD_ITEM_OUTPUT_WINDOW_MAX_BYTES]` (the default when absent).
fn window_of(
    bytes: &[u8],
    query: ThreadItemOutputWindowQuery,
    tool_use_id: &str,
    complete: bool,
    truncated: bool,
) -> ThreadItemOutputWindowResponse {
    let offset = usize::try_from(query.offset.unwrap_or(0).max(0)).unwrap_or(usize::MAX);
    let max_bytes = query.max_bytes.map_or(THREAD_ITEM_OUTPUT_WINDOW_DEFAULT_BYTES, |max| {
        usize::try_from(max.max(1)).unwrap_or(usize::MAX).min(THREAD_ITEM_OUTPUT_WINDOW_MAX_BYTES)
    });
    let (start, end) = utf8_window(bytes, offset, max_bytes);
    ThreadItemOutputWindowResponse {
        tool_use_id: tool_use_id.to_owned(),
        offset: start as i64,
        text: rt::buffer::to_utf8_range(bytes, start, end),
        total_bytes: bytes.len() as i64,
        next_offset: (end < bytes.len()).then_some(end as i64),
        complete,
        truncated,
    }
}

/// One window of a whole join: the answer of a store that keeps no cache (the orchestrator's fallback).
pub fn tool_output_window(joined: &ThreadItemOutputResponse, query: ThreadItemOutputWindowQuery) -> ThreadItemOutputWindowResponse {
    window_of(joined.output.as_bytes(), query, &joined.tool_use_id, joined.complete, joined.truncated)
}

/// A join's running counts: `bytes` is the counter the cap is decided on.
#[derive(Clone, Copy, Debug, Default)]
struct JoinCounters {
    bytes: usize,
    complete: bool,
    truncated: bool,
}

/// The first capacity a join's buffer grows to.
const INITIAL_JOIN_CAPACITY: usize = 4 * 1024;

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
        if let Some(piece) = join_step(&mut self.counters, event, &self.tool_use_id, THREAD_ITEM_OUTPUT_MAX_BYTES) {
            let needed = self.buffer.len() + piece.len();
            reserve(&mut self.buffer, needed);
            self.buffer.extend_from_slice(piece.as_bytes());
        }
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
        window_of(&self.buffer, query, &self.tool_use_id, self.counters.complete, self.counters.truncated)
    }
}

/// Room for `needed` bytes, doubling. The join never passes the cap it is counted against, so this stops growing within a few bytes of it.
fn reserve(buffer: &mut Vec<u8>, needed: usize) {
    if needed <= buffer.capacity() {
        return;
    }
    let doubled = INITIAL_JOIN_CAPACITY.max(buffer.capacity() * 2);
    let grown = needed.max(doubled.min(THREAD_ITEM_OUTPUT_MAX_BYTES + 3));
    buffer.reserve_exact(grown - buffer.len());
}
