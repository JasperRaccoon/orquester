//! Port of apps/daemon/src/agent-host/store/tool-output-cache.ts
//!
//! The store's in-memory cache behind `GET …/items/:itemId/output?offset=&maxBytes=` (one window of a tool call's streamed output) and
//! `GET …/items/:itemId` (an item's newest write), so a reader paging a long output reads the thread's log whole once, not twice per page.
//!
//! Two kinds of entry, each a position in the log plus what was folded from the lines before it:
//! - an **item cursor**, keyed `(thread_id, item_id)`: the item's newest write ([`ItemWrite`]);
//! - a **join**, keyed `(thread_id, tool_use_id)`: the call's streamed output so far
//!   ([`ToolOutputJoin`](super::tool_output::ToolOutputJoin)). Keyed by CALL, never by item.
//!
//! The log is the authority and this is a cache of it:
//! - **Only committed bytes are read**, up to the length the store's appends have reported, never an append still in flight.
//! - **An entry is extended by the tail alone**: a line that does not decode, or whose `seq` does not climb, ends the log for every reader,
//!   and the entry's cursor never passes it.
//! - **Any doubt rebuilds from byte 0**: a log shorter than the cursor, or a first line past the cursor that does not decode or does not carry
//!   the cursor's `seq + 1`.
//! - **A revert invalidates nothing**: the join reads the raw log.
//! - **[`ToolOutputCache::drop_thread`] drops the thread's entries** and bumps its generation, so a scan that started before the delete never
//!   publishes into the thread a recreated log answers for; its reader starts over.
//! - **One scan per entry at a time** (a promise chain per key), and a line is applied only past the cursor's `seq`.
//!
//! Bounded in join bytes, in entries and in idle time, with no timer. An evicted entry is rebuilt from the log: slower, never wrong.
use super::tool_output::{ItemWrite, ToolOutputJoin};
use indexmap::IndexMap;
use orq_api_agent_chat_13::api_pkg::agent_chat::{DomainEvent, ThreadItemOutputWindowQuery, ThreadItemOutputWindowResponse};
use rt::{LocalBoxFuture, Promise, Result};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// What the cache reads the logs through.
#[derive(Clone)]
pub struct ToolOutputCacheOptions {
    /// The thread's `events.ndjson`.
    pub events_path: Rc<dyn Fn(&str) -> String>,
    /// The log's committed length: what the store's appends have reported, a torn tail already cut.
    pub committed_length: Rc<dyn Fn(&str) -> LocalBoxFuture<'static, Result<i64>>>,
    /// The store's own line decoder (JSON + the domain-event envelope), `None` for a line that does not decode.
    pub decode_line: Rc<dyn Fn(&str) -> Option<DomainEvent>>,
    /// Milliseconds, for the idle expiry.
    pub now: Rc<dyn Fn() -> i64>,
    /// A scan yields to the loop after this much synchronous decoding (the store's own slice).
    pub decode_slice_ms: i64,
    pub yield_to_loop: Rc<dyn Fn() -> LocalBoxFuture<'static, ()>>,
}

/// Where an entry has read the log to: just past its last decoded line, and that line's `seq`.
#[derive(Clone, Copy, Debug, Default)]
#[allow(dead_code)]
struct LogCursor {
    byte_offset: i64,
    seq: i64,
    /// The line at `byte_offset` is complete and does not decode, or its `seq` does not climb: the log ends there for every reader, for good
    /// (a committed line never changes).
    stopped: bool,
}

/// One item cursor (`T` = [`ItemWrite`]) or one join (`T` = [`ToolOutputJoin`]).
#[allow(dead_code)]
struct Entry<T> {
    thread_id: String,
    /// The thread's generation the entry was built under.
    generation: i64,
    cursor: LogCursor,
    used_at: i64,
    state: T,
}

/// The entries of one kind, least recently used first.
type Entries<T> = RefCell<IndexMap<String, Rc<RefCell<Entry<T>>>>>;

/// The cache. Shared as `Rc<ToolOutputCache>`.
#[allow(dead_code)]
pub struct ToolOutputCache {
    options: ToolOutputCacheOptions,
    items: Entries<ItemWrite>,
    joins: Entries<ToolOutputJoin>,
    /// The last scan queued per key: the next one runs after it.
    chains: RefCell<IndexMap<String, Promise<()>>>,
    generations: RefCell<IndexMap<String, i64>>,
    epoch: Cell<i64>,
    /// Every thread's generation until its first delete; moved by `clear`.
    baseline: Cell<i64>,
}

/// An empty cache over the logs `options` reads.
pub fn create_tool_output_cache(options: ToolOutputCacheOptions) -> Rc<ToolOutputCache> {
    Rc::new(ToolOutputCache {
        options,
        items: RefCell::default(),
        joins: RefCell::default(),
        chains: RefCell::default(),
        generations: RefCell::default(),
        epoch: Cell::new(0),
        baseline: Cell::new(0),
    })
}

impl ToolOutputCache {
    /// The item's newest write, as of the committed log.
    pub fn item_write(self: &Rc<Self>, thread_id: &str, item_id: &str) -> Promise<Result<ItemWrite>> {
        let _ = (thread_id, item_id);
        todo!()
    }
    /// Drop an item's cursor: the line it recorded no longer checks out, so the next read starts over.
    pub fn forget_item(self: &Rc<Self>, thread_id: &str, item_id: &str) -> Promise<Result<()>> {
        let _ = (thread_id, item_id);
        todo!()
    }
    /// One window of the join of the call the item names, or `None` when it names none.
    pub fn window(
        self: &Rc<Self>,
        thread_id: &str,
        item_id: &str,
        query: ThreadItemOutputWindowQuery,
    ) -> Promise<Result<Option<ThreadItemOutputWindowResponse>>> {
        let _ = (thread_id, item_id, query);
        todo!()
    }
    /// The thread was deleted: its entries go, and a scan already running publishes nothing.
    pub fn drop_thread(&self, thread_id: &str) {
        let _ = thread_id;
        todo!()
    }
    /// Drop everything.
    pub fn clear(&self) {
        todo!()
    }
}
