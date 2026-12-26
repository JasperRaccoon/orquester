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
use super::tool_output::{ItemWrite, ToolOutputJoin, next_item_write};
use indexmap::IndexMap;
use orq_agent_host_1::agent_host::services::EventPosition;
use orq_api_agent_chat_13::api_pkg::agent_chat::{DomainEvent, ThreadItemOutputWindowQuery, ThreadItemOutputWindowResponse};
use rt::fs::{self, FileHandle};
use rt::{Deferred, Error, LocalBoxFuture, Promise, Result, buffer, time};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// The join buffers the cache holds at most: room for four full 8 MiB joins.
const TOOL_OUTPUT_CACHE_MAX_BYTES: usize = 32 * 1024 * 1024;

/// The item cursors the cache holds at most (a few hundred bytes each), and as many joins.
const TOOL_OUTPUT_CACHE_MAX_ENTRIES: usize = 1024;

/// An entry nobody read for this long is dropped the next time the cache is touched.
const TOOL_OUTPUT_CACHE_IDLE_MS: i64 = 10 * 60 * 1000;

/// How much of the log one read takes while an entry catches up.
const SCAN_WINDOW_BYTES: i64 = 4 * 1024 * 1024;

/// A reader whose thread was deleted under it this many times in a row gives up.
const MAX_ATTEMPTS: usize = 3;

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
struct LogCursor {
    byte_offset: i64,
    seq: i64,
    /// The line at `byte_offset` is complete and does not decode, or its `seq` does not climb: the log ends there for every reader, for good
    /// (a committed line never changes).
    stopped: bool,
}

/// What an entry folds from the lines of the log.
trait Folded: 'static {
    /// One more line.
    fn visit(&mut self, event: &DomainEvent, position: EventPosition);
    /// The same entry before the log's first line.
    fn restarted(&self) -> Self;
}

/// An item cursor's state.
struct ItemState {
    item_id: String,
    write: ItemWrite,
}
impl Folded for ItemState {
    fn visit(&mut self, event: &DomainEvent, position: EventPosition) {
        self.write = next_item_write(std::mem::take(&mut self.write), event, &self.item_id, position);
    }
    fn restarted(&self) -> Self {
        Self { item_id: self.item_id.clone(), write: ItemWrite::None }
    }
}
impl Folded for ToolOutputJoin {
    fn visit(&mut self, event: &DomainEvent, _position: EventPosition) {
        self.push(event);
    }
    fn restarted(&self) -> Self {
        Self::new(self.tool_use_id())
    }
}

/// One item cursor (`T` = [`ItemState`]) or one join (`T` = [`ToolOutputJoin`]).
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
pub struct ToolOutputCache {
    options: ToolOutputCacheOptions,
    items: Entries<ItemState>,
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

/// How a scan ended.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Scanned {
    Ok,
    /// The log is not the one the cursor was read from.
    Mismatch,
}

/// A thread id never holds a newline (`is_safe_thread_id`), so the pair is unambiguous.
fn key_of(thread_id: &str, id: &str) -> String {
    format!("{thread_id}\n{id}")
}

/// Drops `key` when it still holds `entry`.
fn forget<T>(entries: &Entries<T>, key: &str, entry: &Rc<RefCell<Entry<T>>>) {
    let mut entries = entries.borrow_mut();
    if entries.get(key).is_some_and(|held| Rc::ptr_eq(held, entry)) {
        entries.shift_remove(key);
    }
}

/// Drops the entries nobody has read since `cutoff`: they are the first ones.
fn expire<T>(entries: &Entries<T>, cutoff: i64) {
    let mut entries = entries.borrow_mut();
    let idle = entries.values().take_while(|entry| entry.borrow().used_at <= cutoff).count();
    entries.drain(..idle);
}

/// Back to the log's start.
fn restart<T: Folded>(entry: &RefCell<Entry<T>>) {
    let mut entry = entry.borrow_mut();
    entry.cursor = LogCursor::default();
    entry.state = entry.state.restarted();
}

impl ToolOutputCache {
    /// The item's newest write, as of the committed log.
    pub fn item_write(self: &Rc<Self>, thread_id: &str, item_id: &str) -> Promise<Result<ItemWrite>> {
        let (cache, thread_id, item_id) = (self.clone(), thread_id.to_owned(), item_id.to_owned());
        rt::spawn(async move { cache.until_settled(&thread_id, async || cache.read_item_write(&thread_id, &item_id).await).await })
    }
    /// Drop an item's cursor: the line it recorded no longer checks out, so the next read starts over.
    pub fn forget_item(self: &Rc<Self>, thread_id: &str, item_id: &str) -> Promise<Result<()>> {
        let key = key_of(thread_id, item_id);
        let cache = self.clone();
        self.serialized(format!("item\n{key}"), async move {
            cache.items.borrow_mut().shift_remove(&key);
            Ok(())
        })
    }
    /// One window of the join of the call the item names, or `None` when it names none.
    pub fn window(
        self: &Rc<Self>,
        thread_id: &str,
        item_id: &str,
        query: ThreadItemOutputWindowQuery,
    ) -> Promise<Result<Option<ThreadItemOutputWindowResponse>>> {
        let (cache, thread_id, item_id) = (self.clone(), thread_id.to_owned(), item_id.to_owned());
        rt::spawn(async move {
            let read = async || {
                let Some(write) = cache.read_item_write(&thread_id, &item_id).await? else { return Ok(None) };
                let ItemWrite::Activity { tool_use_id: Some(tool_use_id), .. } = write else { return Ok(Some(None)) };
                Ok(cache.read_join_window(&thread_id, &tool_use_id, query).await?.map(Some))
            };
            cache.until_settled(&thread_id, read).await
        })
    }
    /// The thread was deleted: its entries go, and a scan already running publishes nothing.
    pub fn drop_thread(&self, thread_id: &str) {
        self.epoch.set(self.epoch.get() + 1);
        self.generations.borrow_mut().insert(thread_id.to_owned(), self.epoch.get());
        self.items.borrow_mut().retain(|_, entry| entry.borrow().thread_id != thread_id);
        self.joins.borrow_mut().retain(|_, entry| entry.borrow().thread_id != thread_id);
    }
    /// Drop everything.
    pub fn clear(&self) {
        self.epoch.set(self.epoch.get() + 1);
        self.baseline.set(self.epoch.get());
        self.generations.borrow_mut().clear();
        self.items.borrow_mut().clear();
        self.joins.borrow_mut().clear();
    }

    fn generation_of(&self, thread_id: &str) -> i64 {
        self.generations.borrow().get(thread_id).copied().unwrap_or_else(|| self.baseline.get())
    }

    /// Runs `task` after the last one queued under `key`.
    fn serialized<T: Clone + 'static>(self: &Rc<Self>, key: String, task: impl Future<Output = Result<T>> + 'static) -> Promise<Result<T>> {
        let settled = Deferred::new();
        let previous = self.chains.borrow_mut().insert(key.clone(), settled.promise());
        let next = rt::spawn(async move {
            if let Some(previous) = previous {
                previous.await;
            }
            task.await
        });
        let (cache, ran) = (self.clone(), next.clone());
        rt::spawn(async move {
            let _ = ran.await;
            settled.resolve(());
            let mut chains = cache.chains.borrow_mut();
            if chains.get(&key).is_some_and(|last| last.ptr_eq(&settled.promise())) {
                chains.shift_remove(&key);
            }
        })
        .detach();
        next
    }

    /// Read the log from the entry's cursor to `to`, handing the entry every line that decodes with a climbing `seq` and moving the cursor
    /// past it, line by line, so the entry and its cursor agree whenever this stops. Streamed a window at a time, never the whole file as one
    /// string, and yielding to the loop like the store's own reads. [`Scanned::Mismatch`] when the log is not the one the cursor was read
    /// from: gone, or its first line past a warm cursor does not decode or does not carry the cursor's `seq + 1`.
    async fn scan<T: Folded>(&self, entry: &RefCell<Entry<T>>, to: i64) -> Result<Scanned> {
        let (from, warm) = {
            let entry = entry.borrow();
            (entry.cursor.byte_offset, entry.cursor.seq > 0)
        };
        let events_path = (self.options.events_path)(&entry.borrow().thread_id);
        let handle = match fs::open(&events_path, "r").await {
            Ok(handle) => handle,
            Err(error) if error.code() == Some("ENOENT") => return Ok(if warm { Scanned::Mismatch } else { Scanned::Ok }),
            Err(error) => return Err(error),
        };
        let scanned = self.scan_handle(&handle, entry, from, to, warm).await;
        handle.close().await?;
        scanned
    }

    async fn scan_handle<T: Folded>(&self, handle: &FileHandle, entry: &RefCell<Entry<T>>, from: i64, to: i64, warm: bool) -> Result<Scanned> {
        let mut position = from;
        // The log offset of `bytes[0]`: the start of the line a window cut in two.
        let mut base = from;
        let mut carry: Vec<u8> = Vec::new();
        let mut first = true;
        let mut slice_started_at = time::now_ms();
        while position < to {
            let read = handle.read_up_to((to - position).min(SCAN_WINDOW_BYTES) as usize, Some(position)).await?;
            if read.is_empty() {
                break;
            }
            position += read.len() as i64;
            let bytes = if carry.is_empty() {
                read
            } else {
                carry.extend_from_slice(&read);
                std::mem::take(&mut carry)
            };
            let mut start = 0;
            while let Some(newline) = buffer::index_of(&bytes, b"\n", start) {
                let byte_offset = base + start as i64;
                let byte_length = (newline - start + 1) as i64;
                let event = if newline > start { (self.options.decode_line)(&buffer::to_utf8_range(&bytes, start, newline)) } else { None };
                let last_seq = entry.borrow().cursor.seq;
                // The line right past a warm cursor is the next one the store wrote (never empty, as the store writes none) or this is
                // another log: a rewritten one can put a newline exactly there.
                if first && warm && event.as_ref().map(|event| event.seq) != Some(last_seq + 1) {
                    return Ok(Scanned::Mismatch);
                }
                first = false;
                if newline == start {
                    // Every reader skips an empty line; the cursor steps over it.
                    entry.borrow_mut().cursor.byte_offset = byte_offset + 1;
                } else {
                    let Some(event) = event.filter(|event| event.seq > last_seq) else {
                        entry.borrow_mut().cursor.stopped = true;
                        return Ok(Scanned::Ok);
                    };
                    {
                        let mut entry = entry.borrow_mut();
                        entry.state.visit(&event, EventPosition { seq: event.seq, byte_offset, byte_length });
                        entry.cursor = LogCursor { byte_offset: byte_offset + byte_length, seq: event.seq, stopped: false };
                    }
                    if time::now_ms() - slice_started_at >= self.options.decode_slice_ms {
                        (self.options.yield_to_loop)().await;
                        slice_started_at = time::now_ms();
                    }
                }
                start = newline + 1;
            }
            carry = bytes.get(start..).unwrap_or_default().to_vec();
            base += start as i64;
        }
        Ok(Scanned::Ok)
    }

    /// Extend an entry to the committed log: by its tail, or, on any doubt, from byte 0.
    async fn catch_up<T: Folded>(&self, entry: &RefCell<Entry<T>>) -> Result<()> {
        let thread_id = entry.borrow().thread_id.clone();
        let committed = (self.options.committed_length)(&thread_id).await?;
        if committed < entry.borrow().cursor.byte_offset {
            restart(entry);
        }
        let cursor = entry.borrow().cursor;
        if cursor.stopped || committed == cursor.byte_offset {
            return Ok(());
        }
        if self.scan(entry, committed).await? == Scanned::Mismatch {
            restart(entry);
            self.scan(entry, committed).await?;
        }
        Ok(())
    }

    /// The entry under `key`, caught up and marked most recently used, or a new one built from the log's start, unless the thread was deleted
    /// while it was read (`None`, stale). A scan that fails drops the entry.
    async fn refresh<T: Folded>(&self, entries: &Entries<T>, key: &str, thread_id: &str, create: impl FnOnce() -> T) -> Result<Option<Rc<RefCell<Entry<T>>>>> {
        let cutoff = (self.options.now)() - TOOL_OUTPUT_CACHE_IDLE_MS;
        expire(&self.items, cutoff);
        expire(&self.joins, cutoff);
        let generation = self.generation_of(thread_id);
        let known = entries.borrow().get(key).filter(|entry| entry.borrow().generation == generation).cloned();
        let entry = known.unwrap_or_else(|| {
            Rc::new(RefCell::new(Entry {
                thread_id: thread_id.to_owned(),
                generation,
                cursor: LogCursor::default(),
                used_at: 0,
                state: create(),
            }))
        });
        if let Err(error) = self.catch_up(&entry).await {
            forget(entries, key, &entry);
            return Err(error);
        }
        if self.generation_of(thread_id) != generation {
            forget(entries, key, &entry);
            return Ok(None);
        }
        entry.borrow_mut().used_at = (self.options.now)();
        let mut entries = entries.borrow_mut();
        entries.shift_remove(key);
        entries.insert(key.to_owned(), entry.clone());
        Ok(Some(entry))
    }

    /// `None`: the thread was deleted meanwhile.
    fn read_item_write(self: &Rc<Self>, thread_id: &str, item_id: &str) -> Promise<Result<Option<ItemWrite>>> {
        let key = key_of(thread_id, item_id);
        let (cache, thread_id, item_id) = (self.clone(), thread_id.to_owned(), item_id.to_owned());
        self.serialized(format!("item\n{key}"), async move {
            let create = || ItemState { item_id, write: ItemWrite::None };
            let Some(entry) = cache.refresh(&cache.items, &key, &thread_id, create).await? else { return Ok(None) };
            let mut items = cache.items.borrow_mut();
            // The entry just read is the newest one.
            let excess = items.len().saturating_sub(TOOL_OUTPUT_CACHE_MAX_ENTRIES);
            items.drain(..excess);
            let write = entry.borrow().state.write.clone();
            Ok(Some(write))
        })
    }

    /// `None`: the thread was deleted meanwhile.
    fn read_join_window(
        self: &Rc<Self>,
        thread_id: &str,
        tool_use_id: &str,
        query: ThreadItemOutputWindowQuery,
    ) -> Promise<Result<Option<ThreadItemOutputWindowResponse>>> {
        let key = key_of(thread_id, tool_use_id);
        let (cache, thread_id, tool_use_id) = (self.clone(), thread_id.to_owned(), tool_use_id.to_owned());
        self.serialized(format!("join\n{key}"), async move {
            let create = || ToolOutputJoin::new(tool_use_id);
            let Some(entry) = cache.refresh(&cache.joins, &key, &thread_id, create).await? else { return Ok(None) };
            let mut joins = cache.joins.borrow_mut();
            let mut bytes: usize = joins.values().map(|other| other.borrow().state.capacity()).sum();
            // The entry just read is the newest one, so it is never the one evicted.
            while joins.len() > 1 && (bytes > TOOL_OUTPUT_CACHE_MAX_BYTES || joins.len() > TOOL_OUTPUT_CACHE_MAX_ENTRIES) {
                if let Some((_, evicted)) = joins.shift_remove_index(0) {
                    bytes -= evicted.borrow().state.capacity();
                }
            }
            // Cut in the same step as the catch-up: the next scan of this call waits for it.
            let window = entry.borrow().state.window(query);
            Ok(Some(window))
        })
    }

    /// Run a read again when its thread was deleted under it, so no answer mixes two logs.
    async fn until_settled<T>(&self, thread_id: &str, read: impl AsyncFn() -> Result<Option<T>>) -> Result<T> {
        for _ in 0..MAX_ATTEMPTS {
            let generation = self.generation_of(thread_id);
            if let Some(result) = read().await?
                && self.generation_of(thread_id) == generation
            {
                return Ok(result);
            }
        }
        Err(Error::new(format!("agent-chat: thread {thread_id} was deleted while its log was read")))
    }
}
