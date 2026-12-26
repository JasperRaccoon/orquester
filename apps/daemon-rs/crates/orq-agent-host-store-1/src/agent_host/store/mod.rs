//! Port of apps/daemon/src/agent-host/store/index.ts
//!
//! The thread store, `<appdir>/daemon/agent/` (spec §5.1).
//!
//! ```text
//! <rootDir>/
//!   threads/<threadId>/
//!     meta.json          the head, rewritten atomically every 50 events and on turn end
//!     events.ndjson      append-only domain events, per-thread monotonic `seq`
//!     state.json         the fold snapshot: a cache of the fold as of one seq (A2)
//!     raw.ndjson         provider frames, rotated + redacted (§3.1)
//!     attachments/<thread>-<uuid>.<ext>   the id `<thread>-<uuid>-<ext>`
//!   pending-attachments/ uploads made before their thread existed, swept after 24 h
//!   receipts.json        commandId -> {seq, status}, a ring of 500
//! ```
//!
//! Invariants:
//! - **`seq` is per thread and monotonic.** Every append for one thread runs on that thread's own promise chain, so two concurrent callers can
//!   never mint the same sequence.
//! - **The receipt is written in the same step that appends the events**, and strictly AFTER them: a receipt must never exist for events that
//!   did not land.
//! - **A thread directory that fails to parse marks THAT thread `error`** with the parse message. It never affects other threads or host
//!   startup.
//! - **A malformed line truncates the fold at that point** rather than discarding the file: `read_all`/`read_tail` stop at the first line that
//!   does not decode and answer `truncated: true`, and §6.3 turns that into a snapshot rather than a replay.
pub mod attachments;
pub mod binding;
pub mod head;
pub mod replay_cursors;
pub mod tool_output;
pub mod tool_output_cache;

use self::replay_cursors::ReplayCursorRing;
use self::tool_output_cache::ToolOutputCache;
use indexmap::{IndexMap, IndexSet};
use orq_agent_host_1::agent_host::services::{Clock, DeleteThreadRefsInput, ForeignThreadRead, IdGen, ThreadStore};
use orq_agent_host_support_1::agent_host::store::raw_log::RawFrameLog;
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    CommandReceipt, ProviderSessionBinding, ThreadHead, ThreadItem, ThreadItemOutputResponse, ThreadItemOutputWindowQuery,
    ThreadItemOutputWindowResponse,
};
use rt::time::Timer;
use rt::{LocalBoxFuture, Promise, Result};
use serde_json::Value;
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

/// Host updates (spec 2026-11-01 P2.3 R16, R18): the threads this host's sweeps may touch, and whether they run at all. Another host's thread
/// is never swept, neither its attachments nor its raw log, and a retiring host sweeps nothing (the primary does).
#[derive(Clone)]
pub struct SweepScope {
    pub owns: Rc<dyn Fn(&str) -> bool>,
    pub suspended: Rc<dyn Fn() -> bool>,
}

/// `CheckpointService::delete_thread_refs`, as [`ThreadStoreOptions::delete_thread_refs`] calls it.
pub type DeleteThreadRefs = Rc<dyn Fn(DeleteThreadRefsInput) -> LocalBoxFuture<'static, Result<()>>>;

/// [`create_thread_store`]'s options; only `root_dir` is required.
#[derive(Clone, Default)]
pub struct ThreadStoreOptions {
    /// `<appdir>/daemon/agent`: the directory that holds `threads/` and `receipts.json`.
    pub root_dir: String,
    /// `None`: the real clock.
    pub clock: Option<Rc<dyn Clock>>,
    /// `None`: random UUIDs. Only `uuid` is asked.
    pub id_gen: Option<Rc<dyn IdGen>>,
    /// Home dirs collapsed to `~` in `raw.ndjson`'s redaction pass (§3.1).
    pub home_dirs: Vec<String>,
    /// Called by `delete_thread` before it removes the directory, so a thread can never be deleted and leave its checkpoint refs behind
    /// (§5.4). The store deliberately owns no git; the `cwd` the service needs is read off the thread's head.
    pub delete_thread_refs: Option<DeleteThreadRefs>,
    /// TS's `logger.warn(message, detail)`: where the store says what it could not make right, today only an append whose rollback failed too.
    /// Silent by default (tests); the host wires its own logger.
    pub warn: Option<Rc<dyn Fn(&str, Value)>>,
    /// `None`: every thread, always.
    pub sweep_scope: Option<SweepScope>,
    /// Host updates (P2.3, P2.5 I1): true while another host may write `receipts.json` beside this one. Each write then merges the ring on
    /// disk first, so neither host's receipts are lost to the other's rewrite. `None`: this host is the file's only writer.
    pub shared_receipts: Option<Rc<dyn Fn() -> bool>>,
}

/// The store, plus the members beyond [`ThreadStore`] that the host reads. Used as `Rc<dyn AgentThreadStore>`.
///
/// It is also TS's `HostThreadStore` (`orchestrator.ts`) and the HTTP server's store, which are the seam with these members optional: every
/// one has a default, "a store without it", which a test's store keeps. The store [`create_thread_store`] makes has them all.
pub trait AgentThreadStore: ThreadStore {
    /// The parse message for a thread marked `error`, or `None` (§5.1).
    fn thread_error(&self, _thread_id: &str) -> Option<String> {
        None
    }
    /// Where an upload made before its thread exists is written. `None` from a store without one.
    fn pending_attachments_dir(&self) -> Option<String> {
        None
    }
    /// `GET /api/sessions/:id/items/:itemId` (§6.3): one item with its FULL, unslimmed payload, or null.
    ///
    /// The item's NEWEST write in the log, never the fold: the newest write for an id is the authoritative one, and an item that aged out of
    /// the fold's activity window (§5.1) is exactly the kind of row a "load full output" click asks for. The tool-output cache's item cursor
    /// says where that write is, so an activity costs the log's tail and one read of its own line; a message (a body only its deltas folded
    /// rebuild) and a line that no longer checks out are read from the whole log.
    ///
    /// Optional: `None` from a store without it; the caller then folds [`ThreadStore::read_all`].
    fn read_item(&self, _thread_id: &str, _item_id: &str) -> Option<Promise<Result<Option<ThreadItem>>>> {
        None
    }
    /// `GET …/items/:itemId/output`: the streamed output of the tool call the item belongs to, every `tool.output` chunk of its
    /// `payload.toolUseId` joined in log order (`tool_output`), or null when the item names no call. One whole read of the log per call.
    ///
    /// Optional: `None` from a store without it; the caller then joins [`ThreadStore::read_all`].
    fn read_tool_output(&self, _thread_id: &str, _item_id: &str) -> Option<Promise<Result<Option<ThreadItemOutputResponse>>>> {
        None
    }
    /// `GET …/items/:itemId/output?offset=&maxBytes=`: one window of the same join, served from the tool-output cache
    /// (`tool_output_cache`), built once per call, then extended by the log's tail alone.
    ///
    /// Optional: `None` from a store without it; the caller then cuts the whole join (`tool_output_window`).
    fn read_tool_output_window(
        &self,
        _thread_id: &str,
        _item_id: &str,
        _window: ThreadItemOutputWindowQuery,
    ) -> Option<Promise<Result<Option<ThreadItemOutputWindowResponse>>>> {
        None
    }
    /// Host updates (spec 2026-11-01 P2.3 R16): a thread another host serves, read off disk without a write and without a cache entry: its
    /// head, its binding and every complete line of its log (a trailing line still being written is left out; no torn tail is cut). `None`
    /// when it does not exist, which a store without this answers for every thread.
    fn read_thread_read_only(&self, _thread_id: &str) -> Promise<Result<Option<ForeignThreadRead>>> {
        Promise::resolved(Ok(None))
    }
    /// Host updates (P2.3 R17): take in the receipts another host wrote to `receipts.json`: an adopted thread's command retried here is then
    /// answered from its receipt, never run twice.
    fn refresh_receipts(&self) -> Promise<Result<()>> {
        Promise::resolved(Ok(()))
    }
    /// Cheap boot cleanup: prune pending/partial uploads and rotated raw logs without reading or folding any conversation history.
    fn sweep_startup(&self) -> Promise<Result<()>> {
        Promise::resolved(Ok(()))
    }
    /// Drop the reconnect cursors (`replay_cursors`) of every thread with no append for `REPLAY_CURSOR_IDLE_MS`, and answer how many. The next
    /// append starts new cursors. `now_ms`: `None` is the clock's.
    fn drop_idle_replay_cursors(&self, _now_ms: Option<i64>) -> i64 {
        0
    }
    /// Stop the background sweeps, close the raw logs and drop the caches, so a host stop is deterministic.
    fn close(&self) {}
}

/// One thread as the store holds it.
#[allow(dead_code)]
struct ThreadRuntime {
    /// Highest sequence known to be on disk.
    seq: Cell<i64>,
    /// Byte length of `events.ndjson`: one `stat` when the thread is first loaded, then advanced by every append's own arithmetic, never
    /// re-`stat`ed per event. The next appended line starts here, which is what makes `AppendResult::positions` exact.
    log_bytes: Cell<i64>,
    head: RefCell<Option<ThreadHead>>,
    /// `binding.json`, cached after the first read. `None`: not read yet; `Some(None)`: read, and this thread has none.
    binding: RefCell<Option<Option<ProviderSessionBinding>>>,
    events_since_head_save: Cell<i64>,
    /// The per-thread write queue: every mutation chains onto it.
    queue: RefCell<Promise<()>>,
    raw: RefCell<Option<Rc<RawFrameLog>>>,
    /// Set when this thread's own directory failed to parse (§5.1).
    error: RefCell<Option<String>>,
    /// The log may still end in a torn fragment the store could not cut. The next append cuts it first, or fails without writing: a batch
    /// glued onto a fragment is one malformed line `read_all` stops at forever.
    torn_tail: Cell<bool>,
    /// Where the thread's newest lines start, from this process's own appends. `None` until the first append, and again once the thread has
    /// been idle `REPLAY_CURSOR_IDLE_MS`. Cleared whenever the log's length is re-read from disk.
    replay_cursors: RefCell<Option<ReplayCursorRing>>,
}

/// `receipts.json` in memory: the ring, and its index by command id.
#[allow(dead_code)]
#[derive(Default)]
struct Receipts {
    /// `None` until the file is first read.
    ring: Option<Vec<CommandReceipt>>,
    index: IndexMap<String, CommandReceipt>,
}

/// The store [`create_thread_store`] makes. Its trait methods answer with work that holds the `Rc` behind `this`.
#[allow(dead_code)]
struct FileThreadStore {
    this: Weak<FileThreadStore>,
    options: ThreadStoreOptions,
    clock: Rc<dyn Clock>,
    ids: Rc<dyn IdGen>,
    threads: RefCell<IndexMap<String, Rc<ThreadRuntime>>>,
    loaded: RefCell<IndexSet<String>>,
    /// In-flight first loads, keyed by thread. Inserted **synchronously** before the first await, so every caller awaits the same promise, the
    /// seed happens exactly once and nobody sees a half-seeded runtime.
    loading: RefCell<IndexMap<String, Promise<Rc<ThreadRuntime>>>>,
    receipts: RefCell<Receipts>,
    receipt_queue: RefCell<Promise<()>>,
    tool_output_cache: Rc<ToolOutputCache>,
    sweep_timer: RefCell<Option<Timer>>,
    replay_cursor_timer: RefCell<Option<Timer>>,
}

/// The store over `options.root_dir`. Reads and creates nothing yet, and starts the two background sweeps: call it on the event loop, and
/// [`AgentThreadStore::close`] it.
pub fn create_thread_store(options: ThreadStoreOptions) -> Rc<dyn AgentThreadStore> {
    let _ = options;
    todo!()
}
