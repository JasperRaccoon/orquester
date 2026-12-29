//! Port of apps/daemon/src/agent-host/store/index.ts
//!
//! The thread store, `<appdir>/daemon/agent/`.
//!
//! ```text
//! <rootDir>/
//!   threads/<threadId>/
//!     meta.json          the head, rewritten atomically every 50 events and on turn end
//!     events.ndjson      append-only domain events, per-thread monotonic `seq`
//!     state.json         the fold snapshot: a cache of the fold as of one seq
//!     raw.ndjson         provider frames, rotated + redacted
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
//!   does not decode and answer `truncated: true`, and the stream turns that into a snapshot rather than a replay.
pub mod attachments;
pub mod binding;
pub mod replay_cursors;
pub mod tool_output;
pub mod tool_output_cache;

use self::attachments::{
    PARTIAL_UPLOAD_MAX_AGE_MS, PENDING_ATTACHMENT_MAX_AGE_MS, PENDING_ATTACHMENT_THREAD_SEGMENT, attachment_file_extension,
    attachment_file_name, attachment_file_name_candidates, create_attachment_id, parse_attachment_file_extension,
    parse_attachment_id_from_relative_path, parse_thread_segment_from_attachment_id, to_safe_thread_attachment_segment,
};
use self::binding::{BINDING_FILE_NAME, MergeSessionBindingInput, merge_session_binding};
use self::replay_cursors::{REPLAY_CURSOR_IDLE_MS, ReplayCursorRing};
use self::tool_output::{ItemWrite, join_tool_output};
use self::tool_output_cache::{ToolOutputCache, ToolOutputCacheOptions, create_tool_output_cache};
use crate::agent_host::orchestration::ownership::is_thread_id;
use indexmap::{IndexMap, IndexSet};
use orq_agent_host_1::agent_host::services::{
    AppendInput, AppendResult, AttachmentFilter, AttachmentPutInput, Clock, CopyPagesOptions, DeleteThreadRefsInput, EventByteRange,
    EventCursor, EventPosition, EventRangeResult, EventsFromResult, ForeignThreadRead, IdGen, LoadHeadOptions, PruneAttachmentsInput,
    SaveFoldSnapshotInput, ThreadStore, ThreadTail, UpsertSessionBindingInput,
};
use orq_agent_host_orchestration_1::agent_host::orchestration::errors::thread_not_found;
use orq_agent_host_orchestration_2::agent_host::orchestration::runtime_seams::{system_clock, system_id_gen};
use orq_agent_host_support_1::agent_host::store::files::{
    CompleteLineSpans, FileWindow, atomic_write_file, file_size_or_zero, read_file_or_null, read_file_window, read_last_complete_line,
    split_complete_line_spans, split_complete_lines, truncate_torn_tail,
};
use orq_agent_host_support_1::agent_host::store::raw_log::{PruneRawLogInput, RawFrameLog, RawLogOptions, prune_raw_log_directory};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    AGENT_CHAT_REPLAY_PAYLOAD_BUDGET_BYTES, AttachmentRef, CommandReceipt, CommandReceiptError, CommandReceiptStatus, DomainEvent,
    DomainEventBase, DomainEventBody, DomainEventMetadata, FOLD_SNAPSHOT_VERSION, FoldSnapshotFile, LOGGED_EVENT, MAX_TURN_FILE_BYTES, MAX_TURN_IMAGE_BYTES,
    ProviderSessionBinding, SUPPORTED_ATTACHMENT_IMAGE_MIME_TYPES, ThreadFoldState, ThreadHead, ThreadItem, ThreadItemOutputResponse,
    ThreadItemOutputWindowQuery, ThreadItemOutputWindowResponse, apply_domain_event, apply_full_history_event, create_empty_thread_state,
    html_render_reference_of_activity_payload, image_tool_reference_of_activity_payload, is_html_render_attachment_id,
    mcp_app_reference_of_activity_payload, parse_fold_snapshot_file, project_head, restore_fold_state, serialize_fold_state,
};
use orq_config_3::config_pkg::{
    AGENT_RECEIPTS_RING_SIZE, AgentCommandReceiptStatus, parse_agent_domain_event, parse_agent_provider_session_binding,
    parse_agent_receipts_file, parse_agent_thread_head,
};
use rt::fs::{self, MkdirOptions, RmOptions};
use rt::promise::enqueue_on;
use rt::time::Timer;
use rt::{Deferred, Error, LocalBoxFuture, Promise, Result, buffer, json, path, str16, time};
use serde::Serialize;
use serde_json::{Value, json};
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

/// Host updates: the threads this host's sweeps may touch, and whether they run at all. Another host's thread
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
    /// Home dirs collapsed to `~` in `raw.ndjson`'s redaction pass.
    pub home_dirs: Vec<String>,
    /// Called by `delete_thread` before it removes the directory, so a thread can never be deleted and leave its checkpoint refs behind.
    /// The store deliberately owns no git; the `cwd` the service needs is read off the thread's head.
    pub delete_thread_refs: Option<DeleteThreadRefs>,
    /// TS's `logger.warn(message, detail)`: where the store says what it could not make right: an append whose rollback failed
    /// too, a receipt that could not be written. Silent by default (tests); the host wires its own logger.
    pub warn: Option<Rc<dyn Fn(&str, Value)>>,
    /// `None`: every thread, always.
    pub sweep_scope: Option<SweepScope>,
    /// Host updates: true while another host may write `receipts.json` beside this one. Each write then merges the ring on
    /// disk first, so neither host's receipts are lost to the other's rewrite. `None`: this host is the file's only writer.
    pub shared_receipts: Option<Rc<dyn Fn() -> bool>>,
}

/// The store, plus the members beyond [`ThreadStore`] that the host reads. Used as `Rc<dyn AgentThreadStore>`.
///
/// It is also TS's `HostThreadStore` (`orchestrator.ts`) and the HTTP server's store, which are the seam with some members optional: each of
/// those has a default, "a store without it", which a test's store keeps. The store [`create_thread_store`] makes has them all.
pub trait AgentThreadStore: ThreadStore {
    /// The parse message for a thread marked `error`, or `None`.
    fn thread_error(&self, _thread_id: &str) -> Option<String> {
        None
    }
    /// Read a thread's head and log again when its error is a file that could not be read, and answer the error it is left with, or `None`. A
    /// thread in error for what its files hold is not read again.
    fn reread_thread(&self, thread_id: &str) -> Promise<Option<String>> {
        Promise::resolved(self.thread_error(thread_id))
    }
    /// Where an upload made before its thread exists is written. `None` from a store without one.
    fn pending_attachments_dir(&self) -> Option<String> {
        None
    }
    /// `GET /api/sessions/:id/items/:itemId`: one item with its FULL, unslimmed payload, or null.
    ///
    /// The item's NEWEST write in the log, never the fold: the newest write for an id is the authoritative one, and an item that aged out of
    /// the fold's activity window is exactly the kind of row a "load full output" click asks for. The tool-output cache's item cursor
    /// says where that write is, so an activity costs the log's tail and one read of its own line; a message (a body only its deltas folded
    /// rebuild) and a line that no longer checks out are read from the whole log.
    fn read_item(&self, thread_id: &str, item_id: &str) -> Promise<Result<Option<ThreadItem>>>;
    /// `GET …/items/:itemId/output`: the streamed output of the tool call the item belongs to, every `tool.output` chunk of its
    /// `payload.toolUseId` joined in log order (`tool_output`), or null when the item names no call. One whole read of the log per call.
    fn read_tool_output(&self, thread_id: &str, item_id: &str) -> Promise<Result<Option<ThreadItemOutputResponse>>>;
    /// `GET …/items/:itemId/output?offset=&maxBytes=`: one window of the same join, served from the tool-output cache
    /// (`tool_output_cache`), built once per call, then extended by the log's tail alone.
    fn read_tool_output_window(
        &self,
        thread_id: &str,
        item_id: &str,
        window: ThreadItemOutputWindowQuery,
    ) -> Promise<Result<Option<ThreadItemOutputWindowResponse>>>;
    /// Host updates: a thread another host serves, read off disk without a write and without a cache entry: its
    /// head, its binding and every complete line of its log (a trailing line still being written is left out; no torn tail is cut). `None`
    /// when it does not exist, which a store without this answers for every thread.
    fn read_thread_read_only(&self, _thread_id: &str) -> Promise<Result<Option<ForeignThreadRead>>> {
        Promise::resolved(Ok(None))
    }
    /// Host updates: take in the receipts another host wrote to `receipts.json`: an adopted thread's command retried here is then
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

/// `meta.json` is rewritten after this many appended events.
const HEAD_CHECKPOINT_EVENTS: i64 = 50;

/// A fold the store runs itself (the attachment sweep's) yields to the event loop every this many events, like the host's cold load: a big log
/// must not starve the health probe.
const FOLD_YIELD_EVENTS: usize = 500;

/// Decoding a log yields to the event loop after this many milliseconds of synchronous work. A historical thread can be hundreds of MB, and
/// parsing it in one go froze health, /providers and /stop long enough for the supervisor to kill an otherwise healthy host.
const DECODE_SLICE_MS: i64 = 8;

/// `setImmediate`.
async fn yield_to_loop() {
    rt::promise::tick().await;
}

/// How far back an image reference's `attachmentId` key is looked for before the id it names.
const REFERENCE_KEY_LOOKBEHIND: usize = 32;

/// The stored extensions that make a file an image for the size bound.
const IMAGE_FILE_EXTENSIONS: [&str; 5] = [".gif", ".jpg", ".jpeg", ".png", ".webp"];

/// Whether an attachment id is an image's: its stored extension is an image extension.
fn is_image_attachment_id(attachment_id: &str) -> bool {
    parse_attachment_file_extension(attachment_id).is_some_and(|extension| IMAGE_FILE_EXTENSIONS.iter().any(|image| image[1..] == extension))
}

/// What a fork copies from an ancestor under the same id (`copy_pages`): a published page or MCP App snapshot (`-html`), or an image an inline
/// image row shows.
fn is_fork_copyable_attachment_id(attachment_id: &str) -> bool {
    is_html_render_attachment_id(attachment_id) || is_image_attachment_id(attachment_id)
}

/// A thread id may name a directory the store creates, reads and recursively deletes, so it is shape-checked here rather than trusted from the
/// caller: one wrong caller would turn a `DELETE` into an arbitrary recursive delete.
fn is_safe_thread_id(thread_id: &str) -> bool {
    is_thread_id(thread_id) && !thread_id.contains("..")
}

fn assert_safe_thread_id(thread_id: &str) -> Result<()> {
    if is_safe_thread_id(thread_id) { Ok(()) } else { Err(Error::new(format!("agent-chat: unusable thread id {}", json::quote(thread_id)))) }
}

/// A byte offset or a sequence as a cursor may carry one: never negative, and a safe integer.
fn is_cursor_count(value: i64) -> bool {
    (0..=9_007_199_254_740_991).contains(&value)
}

/// An unreferenced attachment younger than this is never swept: it is a file uploaded for a turn that has not dispatched yet.
const UNREFERENCED_ATTACHMENT_GRACE_MS: i64 = PENDING_ATTACHMENT_MAX_AGE_MS;

/// `receipts.json.lock` (host updates): how long a writer waits for it, how often it asks, when it is stale.
const RECEIPTS_LOCK_WAIT_MS: i64 = 2_000;
const RECEIPTS_LOCK_RETRY_MS: i64 = 10;
const RECEIPTS_LOCK_STALE_MS: i64 = 10_000;

/// Default cadence for the background sweep.
const DEFAULT_SWEEP_INTERVAL_MS: i64 = 6 * 60 * 60 * 1000;

/// One line of the log, or `None` for one that does not decode.
fn decode_line(line: &str) -> Option<DomainEvent> {
    let envelope = parse_agent_domain_event(&json::parse(line).ok()?)?;
    Some(DomainEvent {
        body: DomainEventBody::from_parts(&envelope.r#type, envelope.payload),
        base: DomainEventBase {
            seq: envelope.seq,
            event_id: envelope.event_id,
            thread_id: envelope.thread_id,
            occurred_at: envelope.occurred_at,
            command_id: envelope.command_id,
            causation_event_id: envelope.causation_event_id,
            metadata: DomainEventMetadata::from_json(&json::to_value(&envelope.metadata)).ok()?,
            origin: LOGGED_EVENT.clone(),
        },
    })
}

/// `meta.json` as parsed JSON, validated.
fn decode_head(value: &Value) -> Option<ThreadHead> {
    json::from_value(json::to_value(&parse_agent_thread_head(value)?)).ok()
}

/// The receipts of a `receipts.json`, or `None` when it is not JSON.
fn decode_receipts(raw: &str) -> Option<Vec<CommandReceipt>> {
    let file = parse_agent_receipts_file(&json::parse(raw).ok()?);
    let receipts = file.receipts.into_iter().map(|receipt| CommandReceipt {
        command_id: receipt.command_id,
        thread_id: receipt.thread_id,
        seq: receipt.seq,
        status: match receipt.status {
            AgentCommandReceiptStatus::Accepted => CommandReceiptStatus::Accepted,
            AgentCommandReceiptStatus::Rejected => CommandReceiptStatus::Rejected,
        },
        accepted_at: receipt.accepted_at,
        error: receipt.error.map(|error| CommandReceiptError { code: error.code, message: error.message, detail: error.detail, origin: rt::Origin::new() }),
        origin: rt::Origin::new(),
    });
    Some(receipts.collect())
}

/// `receipts.json`, as it is written.
#[derive(Serialize)]
struct ReceiptsFile<'a> {
    version: i64,
    receipts: &'a [CommandReceipt],
}

/// `binding.json`, as it is written.
#[derive(Serialize)]
struct BindingFile<'a> {
    version: i64,
    #[serde(flatten)]
    binding: &'a ProviderSessionBinding,
}

/// What [`decode_window`] decoded.
struct DecodedWindow {
    events: Vec<Rc<DomainEvent>>,
    positions: Vec<EventPosition>,
    /// Complete lines in the window, decoded or not.
    lines: usize,
    truncated: bool,
}

/// Decode the complete lines of a byte window that starts at `base_offset` in the log, with each event's absolute position. Stops at the first
/// line that does not decode or whose sequence does not climb (`read_log`'s rule) and reports it, like a torn trailing fragment, as
/// `truncated`. Yields like `read_log`: a cold load reads the whole log through here.
async fn decode_window(bytes: &[u8], base_offset: i64) -> DecodedWindow {
    let CompleteLineSpans { spans, torn } = split_complete_line_spans(bytes);
    let mut decoded = DecodedWindow { events: Vec::new(), positions: Vec::new(), lines: spans.len(), truncated: torn };
    let mut previous = 0;
    let mut slice_started_at = time::now_ms();
    for span in spans {
        let event = decode_line(&buffer::to_utf8_range(bytes, span.start, span.newline)).filter(|event| event.seq > previous);
        let Some(event) = event else {
            decoded.truncated = true;
            break;
        };
        previous = event.seq;
        decoded.positions.push(EventPosition {
            seq: event.seq,
            byte_offset: base_offset + span.start as i64,
            byte_length: (span.newline - span.start + 1) as i64,
        });
        decoded.events.push(Rc::new(event));
        if time::now_ms() - slice_started_at >= DECODE_SLICE_MS {
            yield_to_loop().await;
            slice_started_at = time::now_ms();
        }
    }
    decoded
}

type ApplyEvent = fn(ThreadFoldState, &DomainEvent) -> ThreadFoldState;

/// `apply_event` over `events`, yielding to the loop every [`FOLD_YIELD_EVENTS`].
async fn fold_forward(state: ThreadFoldState, events: &[Rc<DomainEvent>], apply_event: ApplyEvent) -> ThreadFoldState {
    let mut folded = state;
    for (index, event) in events.iter().enumerate() {
        folded = apply_event(folded, event);
        if (index + 1).is_multiple_of(FOLD_YIELD_EVENTS) {
            yield_to_loop().await;
        }
    }
    folded
}

/// Every attachment id a thread's SURVIVING items still reference.
fn referenced_attachment_ids(state: &ThreadFoldState) -> IndexSet<String> {
    /// Anything `AttachmentRef`-shaped counts, wherever it sits: a message's own list, or an answered question that carried files.
    fn visit(value: &Value, depth: usize, referenced: &mut IndexSet<String>) {
        if depth > 8 {
            return;
        }
        match value {
            Value::Array(list) => list.iter().for_each(|entry| visit(entry, depth + 1, referenced)),
            Value::Object(record) => {
                if let Some(Value::String(id)) = record.get("id")
                    && record.get("name").is_some_and(Value::is_string)
                {
                    referenced.insert(id.clone());
                }
                record.values().for_each(|entry| visit(entry, depth + 1, referenced));
            }
            _ => {}
        }
    }
    let mut referenced = IndexSet::new();
    for item in state.items.iter() {
        match item {
            ThreadItem::Message(message) => {
                referenced.extend(message.attachments.iter().flatten().map(|attachment| attachment.id().to_owned()));
                let chips = message.context.iter().flatten().filter(|chip| chip.kind == "attachment");
                referenced.extend(chips.filter_map(|chip| chip.r#ref.clone()));
            }
            ThreadItem::Activity(activity) => {
                visit(&activity.payload, 0, &mut referenced);
                // An agent's published page: its reference sits in the tool's result, as JSON text more often than not.
                referenced.extend(html_render_reference_of_activity_payload(&activity.payload).map(|page| page.attachment_id));
                // An MCP App's snapshot: its reference sits on the call's row.
                referenced.extend(mcp_app_reference_of_activity_payload(&activity.payload).map(|app| app.attachment_id));
                // An inline image row.
                let images = image_tool_reference_of_activity_payload(&activity.payload).map(|reference| reference.images);
                referenced.extend(images.into_iter().flatten().map(|image| image.attachment_id));
            }
        }
    }
    referenced
}

/// Whether the log text `bytes` names `id`; `as_reference`: as an image reference's `attachmentId` (`"attachmentId":"<id>`, or escaped once or
/// more inside a JSON string).
fn names_attachment(bytes: &[u8], id: &str, as_reference: bool) -> bool {
    let mut from = 0;
    while let Some(at) = buffer::index_of(bytes, id.as_bytes(), from) {
        if !as_reference {
            return true;
        }
        let before = &bytes[at.saturating_sub(REFERENCE_KEY_LOOKBEHIND)..at];
        if rt::re!(r#"attachmentId\\*"\s*:\s*\\*"$"#).test(&buffer::to_latin1(before)) {
            return true;
        }
        from = at + 1;
    }
    false
}

async fn sweep_directory(dir: &str, now_ms: i64, keep: impl Fn(&str) -> bool) {
    let Ok(entries) = fs::readdir(dir).await else { return };
    for entry in entries {
        let file_path = path::join(&[dir, &entry]);
        let mut max_age_ms = PARTIAL_UPLOAD_MAX_AGE_MS;
        if !entry.ends_with(".part") {
            let Some(attachment_id) = parse_attachment_id_from_relative_path(&entry) else { continue };
            if keep(&attachment_id) {
                continue;
            }
            max_age_ms = UNREFERENCED_ATTACHMENT_GRACE_MS;
        }
        let Ok(stat) = fs::stat(&file_path).await else { continue };
        if now_ms as f64 - stat.mtime_ms() > max_age_ms as f64 {
            let _ = fs::rm(&file_path, RmOptions::FORCE).await;
        }
    }
}

async fn find_attachment_file(dir: &str, attachment_id: &str) -> Option<String> {
    for candidate in attachment_file_name_candidates(attachment_id) {
        let file_path = path::join(&[dir, &candidate]);
        if fs::access(&file_path, fs::constants::F_OK).await.is_ok() {
            return Some(file_path);
        }
    }
    None
}

/// One thread as the store holds it.
struct ThreadRuntime {
    /// Highest sequence known to be on disk.
    seq: Cell<i64>,
    /// Byte length of `events.ndjson`: one `stat` when the thread is first loaded, then advanced by every append's own arithmetic, never
    /// re-`stat`ed per event. The next appended line starts here, which is what makes `AppendResult::positions` exact.
    log_bytes: Cell<i64>,
    head: RefCell<Option<Rc<ThreadHead>>>,
    /// `meta.json` could not be read, so `head` lacks what only that file holds.
    head_unread: Cell<bool>,
    /// `binding.json`, cached after the first read. `None`: not read yet; `Some(None)`: read, and this thread has none.
    binding: RefCell<Option<Option<ProviderSessionBinding>>>,
    events_since_head_save: Cell<i64>,
    /// The per-thread write queue: every mutation chains onto it.
    queue: RefCell<Promise<()>>,
    raw: RefCell<Option<Rc<RawFrameLog>>>,
    /// Set when this thread's own directory failed to parse.
    error: RefCell<Option<String>>,
    /// `error` says that a file could not be READ, not that its content is bad, so reading it again may clear it
    /// ([`AgentThreadStore::reread_thread`]).
    read_failed: Cell<bool>,
    /// The second read under way, which every caller shares: `error` is not settled before it ends.
    rereading: RefCell<Option<Promise<Option<String>>>>,
    /// The end of the log could not be read or repaired, so it may be a torn fragment and `seq` may not be the last one on disk. The next
    /// append settles both first, or fails without writing: a batch glued onto a fragment, or one that re-uses a sequence, is where
    /// `read_all` stops forever.
    unsettled_tail: Cell<bool>,
    /// Where the thread's newest lines start, from this process's own appends. `None` until the first append, and again once the thread has
    /// been idle `REPLAY_CURSOR_IDLE_MS`. Cleared whenever the log's length is re-read from disk.
    replay_cursors: RefCell<Option<ReplayCursorRing>>,
}
impl ThreadRuntime {
    fn new() -> Self {
        Self {
            seq: Cell::new(0),
            log_bytes: Cell::new(0),
            head: RefCell::default(),
            head_unread: Cell::new(false),
            binding: RefCell::default(),
            events_since_head_save: Cell::new(0),
            queue: RefCell::new(Promise::resolved(())),
            raw: RefCell::default(),
            error: RefCell::default(),
            read_failed: Cell::new(false),
            rereading: RefCell::default(),
            unsettled_tail: Cell::new(false),
            replay_cursors: RefCell::default(),
        }
    }
    fn set_error(&self, error: String) {
        *self.error.borrow_mut() = Some(error);
    }
    /// `entry.error ??= …`.
    fn set_first_error(&self, error: impl FnOnce() -> String) {
        self.error.borrow_mut().get_or_insert_with(error);
    }
}

/// Where a log ends ([`Files::read_log_end`]).
struct LogEnd {
    seq: i64,
    /// Its last complete line does not decode.
    corrupt: bool,
}

/// `receipts.json` in memory: the ring, and its index by command id.
#[derive(Default)]
struct Receipts {
    /// `None` until the file is first read.
    ring: Option<Vec<CommandReceipt>>,
    index: IndexMap<String, CommandReceipt>,
}
impl Receipts {
    fn load(&mut self, receipts: Vec<CommandReceipt>) {
        self.index = receipts.iter().map(|receipt| (receipt.command_id.clone(), receipt.clone())).collect();
        self.ring = Some(receipts);
    }
    /// The oldest receipts past the ring's size go.
    fn evict(&mut self) {
        let Some(ring) = &mut self.ring else { return };
        for evicted in ring.drain(..ring.len().saturating_sub(AGENT_RECEIPTS_RING_SIZE)) {
            self.index.swap_remove(&evicted.command_id);
        }
    }
}

/// The store [`create_thread_store`] makes: a handle, so its trait methods answer with work that holds the `Rc`.
struct FileThreadStore(Rc<Files>);

struct Files {
    options: ThreadStoreOptions,
    clock: Rc<dyn Clock>,
    ids: Rc<dyn IdGen>,
    pending_dir: String,
    threads: RefCell<IndexMap<String, Rc<ThreadRuntime>>>,
    loaded: RefCell<IndexSet<String>>,
    /// Threads deleted here: a provider's late raw frame or a late attachment must not make the directory again.
    deleted: RefCell<IndexSet<String>>,
    /// In-flight first loads, keyed by thread: every caller awaits the same promise, so the seed happens exactly once and nobody sees a
    /// half-seeded runtime (a `seq` of 0 there would mint sequences already on disk).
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
    let clock = options.clock.clone().unwrap_or_else(system_clock);
    let ids = options.id_gen.clone().unwrap_or_else(system_id_gen);
    let files = Rc::new_cyclic(|files: &Weak<Files>| {
        let (files, root_dir, cache_clock) = (files.clone(), options.root_dir.clone(), clock.clone());
        Files {
            pending_dir: path::join(&[&options.root_dir, "pending-attachments"]),
            clock,
            ids,
            options,
            threads: RefCell::default(),
            loaded: RefCell::default(),
            deleted: RefCell::default(),
            loading: RefCell::default(),
            receipts: RefCell::default(),
            receipt_queue: RefCell::new(Promise::resolved(())),
            tool_output_cache: create_tool_output_cache(ToolOutputCacheOptions {
                events_path: Rc::new(move |thread_id| path::join(&[&root_dir, "threads", thread_id, "events.ndjson"])),
                // Loading the thread first is what cuts a torn tail before any window reads it.
                committed_length: Rc::new(move |thread_id| {
                    let (files, thread_id) = (files.upgrade(), thread_id.to_owned());
                    Box::pin(async move {
                        let files = files.ok_or_else(|| Error::new("agent-chat: the thread store is gone"))?;
                        Ok(files.ensure_loaded(&thread_id)?.await.log_bytes.get())
                    })
                }),
                decode_line: Rc::new(decode_line),
                now: Rc::new(move || clock_ms(&*cache_clock)),
                decode_slice_ms: DECODE_SLICE_MS,
                yield_to_loop: Rc::new(|| Box::pin(yield_to_loop())),
            }),
            sweep_timer: RefCell::default(),
            replay_cursor_timer: RefCell::default(),
        }
    });

    let sweeper = Rc::downgrade(&files);
    let sweep = move || {
        // Best effort and never awaited by anything: a sweep that fails costs disk, never a turn.
        if let Some(files) = sweeper.upgrade() {
            rt::spawn(async move { files.prune_attachments(PruneAttachmentsInput::default()).await }).detach();
        }
    };
    files.sweep_timer.replace(Some(time::set_interval(DEFAULT_SWEEP_INTERVAL_MS, sweep).unref()));
    // Reconnect cursors live only while their thread is being written to (`replay_cursors`).
    let dropper = Rc::downgrade(&files);
    let drop_cursors = move || {
        if let Some(files) = dropper.upgrade() {
            files.drop_idle_replay_cursors(None);
        }
    };
    files.replay_cursor_timer.replace(Some(time::set_interval(REPLAY_CURSOR_IDLE_MS, drop_cursors).unref()));

    Rc::new(FileThreadStore(files))
}

/// `clock.now().getTime()`.
fn clock_ms(clock: &dyn Clock) -> i64 {
    clock.now().ms().unwrap_or_default()
}

impl Files {
    // The layout, relative to `root_dir`. `orq-config`'s `agent_chat_*_path` helpers take the APPDIR and compute `<appdir>/daemon/agent/…`;
    // `root_dir` is already that directory.
    fn threads_dir(&self) -> String {
        path::join(&[&self.options.root_dir, "threads"])
    }
    fn thread_path(&self, thread_id: &str, name: &str) -> String {
        path::join(&[&self.options.root_dir, "threads", thread_id, name])
    }
    fn meta_path(&self, thread_id: &str) -> String {
        self.thread_path(thread_id, "meta.json")
    }
    fn events_path(&self, thread_id: &str) -> String {
        self.thread_path(thread_id, "events.ndjson")
    }
    fn state_path(&self, thread_id: &str) -> String {
        self.thread_path(thread_id, "state.json")
    }
    fn attachments_dir(&self, thread_id: &str) -> String {
        self.thread_path(thread_id, "attachments")
    }
    fn receipts_path(&self) -> String {
        path::join(&[&self.options.root_dir, "receipts.json"])
    }
    fn now_ms(&self) -> i64 {
        clock_ms(&*self.clock)
    }

    // receipts

    async fn load_receipts(&self) -> Result<()> {
        if self.receipts.borrow().ring.is_some() {
            return Ok(());
        }
        let raw = read_file_or_null(&self.receipts_path()).await?;
        // A receipt ring is a de-duplication cache: losing it costs at most one replayed command, never a thread.
        self.receipts.borrow_mut().load(raw.as_deref().and_then(decode_receipts).unwrap_or_default());
        Ok(())
    }

    /// Runs on the shared receipt queue so two commands cannot race the file.
    fn enqueue_receipt<T: Clone + 'static>(&self, task: impl Future<Output = Result<T>> + 'static) -> Promise<Result<T>> {
        enqueue_on(&self.receipt_queue, task)
    }

    /// Host updates: the receipts another host wrote since this one read the file, taken into the ring (oldest first, ahead of this host's own),
    /// never over one it holds.
    async fn merge_receipts_from_disk(&self) -> Result<()> {
        self.load_receipts().await?;
        let Some(raw) = read_file_or_null(&self.receipts_path()).await? else { return Ok(()) };
        let Some(disk) = decode_receipts(&raw) else { return Ok(()) };
        let mut receipts = self.receipts.borrow_mut();
        let theirs: Vec<CommandReceipt> = disk.into_iter().filter(|entry| !receipts.index.contains_key(&entry.command_id)).collect();
        if theirs.is_empty() {
            return Ok(());
        }
        receipts.index.extend(theirs.iter().map(|entry| (entry.command_id.clone(), entry.clone())));
        receipts.ring.get_or_insert_default().splice(0..0, theirs);
        receipts.evict();
        Ok(())
    }

    /// Host updates: while another host writes `receipts.json` too, the read-merge-write is one step across both processes, under
    /// `receipts.json.lock`, taken with `O_EXCL`. A lock older than [`RECEIPTS_LOCK_STALE_MS`] belongs to a host that died holding it and is
    /// broken; one not had within [`RECEIPTS_LOCK_WAIT_MS`] is written without (a receipt is a de-duplication cache: at worst one replayed
    /// command, never a thread).
    async fn with_receipts_lock<T>(&self, task: impl Future<Output = Result<T>>) -> Result<T> {
        let lock_path = format!("{}.lock", self.receipts_path());
        let deadline = time::now_ms() + RECEIPTS_LOCK_WAIT_MS;
        let mut held = false;
        while !held {
            let taken = async { fs::open_with_mode(&lock_path, "wx", 0o600).await?.close().await }.await;
            let Err(error) = taken else {
                held = true;
                continue;
            };
            if error.code() != Some("EEXIST") {
                break;
            }
            let since = fs::stat(&lock_path).await.ok().map(|stat| stat.mtime_ms());
            if since.is_some_and(|since| time::now_ms() as f64 - since > RECEIPTS_LOCK_STALE_MS as f64) {
                fs::rm(&lock_path, RmOptions::FORCE).await?;
                continue;
            }
            if time::now_ms() >= deadline {
                break;
            }
            time::sleep(RECEIPTS_LOCK_RETRY_MS).await;
        }
        let answer = task.await;
        if held {
            let _ = fs::rm(&lock_path, RmOptions::FORCE).await;
        }
        answer
    }

    async fn write_receipt(&self, receipt: CommandReceipt) -> Result<()> {
        // In memory first: a retry is answered from here even when the file cannot be read or written, and the next write carries the receipt
        // to disk.
        self.hold_receipt(receipt).await?;
        if self.options.shared_receipts.as_ref().is_some_and(|shared| shared()) {
            let merge_and_write = async {
                self.merge_receipts_from_disk().await?;
                self.write_receipts_file().await
            };
            return self.with_receipts_lock(merge_and_write).await;
        }
        self.write_receipts_file().await
    }

    async fn hold_receipt(&self, receipt: CommandReceipt) -> Result<()> {
        self.load_receipts().await?;
        let mut receipts = self.receipts.borrow_mut();
        let ring = receipts.ring.get_or_insert_default();
        if let Some(existing) = ring.iter().position(|entry| entry.command_id == receipt.command_id) {
            ring.remove(existing);
        }
        ring.push(receipt.clone());
        receipts.evict();
        receipts.index.insert(receipt.command_id.clone(), receipt);
        Ok(())
    }

    async fn write_receipts_file(&self) -> Result<()> {
        // Compact, not pretty-printed: this file is rewritten once per command and the indentation roughly doubled the bytes fsynced each time.
        let contents = {
            let receipts = self.receipts.borrow();
            let receipts = receipts.ring.as_deref().unwrap_or_default();
            format!("{}\n", json::stringify(&ReceiptsFile { version: 1, receipts }))
        };
        atomic_write_file(&self.receipts_path(), &contents).await
    }

    // per-thread runtime

    fn runtime(&self, thread_id: &str) -> Result<Rc<ThreadRuntime>> {
        assert_safe_thread_id(thread_id)?;
        let mut threads = self.threads.borrow_mut();
        Ok(threads.entry(thread_id.to_owned()).or_insert_with(|| Rc::new(ThreadRuntime::new())).clone())
    }

    /// Seed a thread's sequence and head from disk, once. A failure here marks THIS thread `error`; it never propagates.
    fn ensure_loaded(self: &Rc<Self>, thread_id: &str) -> Result<Promise<Rc<ThreadRuntime>>> {
        let entry = self.runtime(thread_id)?;
        if self.loaded.borrow().contains(thread_id) {
            return Ok(Promise::resolved(entry));
        }
        if let Some(in_flight) = self.loading.borrow().get(thread_id) {
            return Ok(in_flight.clone());
        }
        let loaded = Deferred::new();
        self.loading.borrow_mut().insert(thread_id.to_owned(), loaded.promise());
        let (files, thread_id, answer) = (self.clone(), thread_id.to_owned(), loaded.promise());
        rt::spawn(async move {
            files.load_runtime(&thread_id, &entry).await;
            files.loading.borrow_mut().shift_remove(&thread_id);
            loaded.resolve(entry);
        })
        .detach();
        Ok(answer)
    }

    /// Read `meta.json` into the entry and answer the head it holds. A missing or unreadable file answers `None` and leaves the entry's head; one
    /// that holds no head clears it. A failure marks THIS thread `error`; it never propagates.
    async fn read_head_into(&self, thread_id: &str, entry: &ThreadRuntime) -> Option<ThreadHead> {
        let raw = match read_file_or_null(&self.meta_path(thread_id)).await {
            Ok(raw) => {
                entry.head_unread.set(false);
                raw?
            }
            Err(error) => {
                entry.set_error(format!("meta.json is unreadable: {}", error.message()));
                entry.read_failed.set(true);
                entry.head_unread.set(true);
                return None;
            }
        };
        let head = match json::parse(&raw) {
            Ok(decoded) => {
                let head = decode_head(&decoded);
                if head.is_none() {
                    entry.set_error("meta.json does not match the thread head schema".to_owned());
                }
                head
            }
            Err(error) => {
                entry.set_error(format!("meta.json is not JSON: {}", error.message()));
                None
            }
        };
        *entry.head.borrow_mut() = head.clone().map(Rc::new);
        head
    }

    /// Also the second read of an entry whose first one failed, which its caller runs on the thread's write queue. A head the entry holds by then
    /// is at least as new as the file.
    async fn load_runtime(&self, thread_id: &str, entry: &ThreadRuntime) {
        entry.error.take();
        entry.read_failed.set(false);
        entry.unsettled_tail.set(false);
        if let Some(cursors) = entry.replay_cursors.borrow_mut().as_mut() {
            cursors.clear();
        }
        let holds_head = self.loaded.borrow().contains(thread_id) && entry.head.borrow().is_some();
        if !holds_head {
            self.read_head_into(thread_id, entry).await;
        }

        // A torn trailing fragment is a batch that never completed: `append` writes a whole batch and fsyncs before it answers, so nobody was
        // told about it. Cut it BEFORE anything appends: the next batch would otherwise be written onto it, one glued, malformed line that
        // `read_all` stops at forever while position-based reads step over it. A complete line that does not decode ends with its newline and is
        // left alone: that stays the truncated read. The size this answers is the one `stat` behind every position this store reports.
        let events_path = self.events_path(thread_id);
        match truncate_torn_tail(&events_path).await {
            Ok(size) => entry.log_bytes.set(size),
            Err(error) => {
                entry.set_first_error(|| format!("events.ndjson could not be read or repaired: {}", error.message()));
                entry.log_bytes.set(file_size_or_zero(&events_path).await.unwrap_or(0));
                entry.read_failed.set(true);
                entry.unsettled_tail.set(true);
            }
        }

        // The log is authoritative for the sequence, even when `meta.json` is stale or gone: reading the last complete line is what makes boot
        // cheap.
        match self.read_log_end(thread_id).await {
            Ok(end) => {
                entry.seq.set(end.seq);
                if end.corrupt {
                    entry.set_first_error(|| "events.ndjson has a line that does not decode".to_owned());
                }
            }
            Err(error) => {
                entry.read_failed.set(true);
                entry.unsettled_tail.set(true);
                entry.set_first_error(|| format!("events.ndjson is unreadable: {}", error.message()));
            }
        }

        // A head ahead of the log means the log lost its tail. The log wins for ordering; the head keeps its fields.
        if let Some(head) = entry.head.borrow_mut().as_mut()
            && head.seq > entry.seq.get()
        {
            Rc::make_mut(head).seq = entry.seq.get();
        }
        // Marked loaded only now, with `seq` seeded: anything earlier is the race.
        self.loaded.borrow_mut().insert(thread_id.to_owned());
    }

    /// The sequence the log ends at, from its last complete line; an error when the log cannot be read. A `corrupt` last line (an unknown TYPE
    /// decodes fine) costs a full scan, and then the highest sequence the file mentions rather than the scan's: the scan stops AT the bad line,
    /// so trusting it would let the next append re-use a sequence that is already on disk.
    async fn read_log_end(&self, thread_id: &str) -> Result<LogEnd> {
        let Some(last_line) = read_last_complete_line(&self.events_path(thread_id)).await? else {
            return Ok(LogEnd { seq: 0, corrupt: false });
        };
        if let Some(event) = decode_line(&last_line) {
            return Ok(LogEnd { seq: event.seq, corrupt: false });
        }
        let tail = self.read_log(thread_id).await?;
        Ok(LogEnd { seq: tail.seq.max(self.highest_seq_on_disk(thread_id).await?), corrupt: true })
    }

    /// Re-seed a loaded entry's `seq` and `log_bytes` from the file, exactly as [`Self::load_runtime`] seeds them, after a write the store could
    /// not undo. The torn-tail cut is attempted again, the length is what the file says, and the sequence is the last complete line's, as
    /// [`Self::read_log_end`] answers it. Never fails: this runs inside a failure path that is about to report its own error.
    async fn resync_from_disk(&self, thread_id: &str, entry: &ThreadRuntime) {
        let events_path = self.events_path(thread_id);
        // Positions recorded before a write nobody can account for are not trusted.
        if let Some(cursors) = entry.replay_cursors.borrow_mut().as_mut() {
            cursors.clear();
        }
        match truncate_torn_tail(&events_path).await {
            Ok(size) => {
                entry.log_bytes.set(size);
                entry.unsettled_tail.set(false);
            }
            Err(_) => {
                if let Ok(size) = file_size_or_zero(&events_path).await {
                    entry.log_bytes.set(size);
                }
                entry.unsettled_tail.set(true);
            }
        }
        match self.read_log_end(thread_id).await {
            Ok(end) => entry.seq.set(end.seq),
            // Unreadable: keep the advanced counter (above anything on disk is the one place a sequence can never collide) until the next append
            // can read it.
            Err(_) => entry.unsettled_tail.set(true),
        }
    }

    /// The log from a recorded cursor to its end. A cursor is only trusted while the line at its offset carries `after_seq + 1`: a log that is
    /// shorter, rewritten, or cut mid-line there answers `mismatch` with nothing read, and the caller starts again from byte 0. The log is the
    /// authority, never the cursor.
    async fn read_events_from(self: &Rc<Self>, thread_id: &str, input: EventCursor) -> Result<EventsFromResult> {
        self.ensure_loaded(thread_id)?.await;
        let EventCursor { byte_offset, after_seq } = input;
        let stale = EventsFromResult { seq: after_seq, log_bytes: byte_offset, mismatch: true, ..EventsFromResult::default() };
        // Checked BEFORE any read: position -1 means "the current position" to `read(2)`, which would silently read from the top.
        if !is_cursor_count(byte_offset) || !is_cursor_count(after_seq) {
            return Ok(stale);
        }
        let window = read_file_window(&self.events_path(thread_id), byte_offset, None).await?;
        let FileWindow { bytes, size } = window.unwrap_or(FileWindow { bytes: Vec::new(), size: 0 });
        if size < byte_offset {
            return Ok(stale);
        }
        // The line at a cursor past the log's start is the next one the store wrote, never empty, as the store writes none. A rewritten log can
        // put a newline exactly there, and skipping it as an empty line would take the line after it for the cursor's next one.
        if byte_offset > 0 && bytes.first() == Some(&b'\n') {
            return Ok(stale);
        }
        let decoded = decode_window(&bytes, byte_offset).await;
        // The first complete line decides: it must decode AND carry after_seq + 1.
        if decoded.lines > 0 && decoded.events.first().map(|event| event.seq) != Some(after_seq + 1) {
            return Ok(stale);
        }
        let last = decoded.positions.last().copied();
        Ok(EventsFromResult {
            events: decoded.events,
            positions: decoded.positions,
            truncated: decoded.truncated,
            seq: last.map_or(after_seq, |last| last.seq),
            log_bytes: last.map_or(byte_offset, |last| last.byte_offset + last.byte_length),
            mismatch: false,
        })
    }

    /// Chain one mutation onto a thread's write queue.
    fn enqueue<T: Clone + 'static>(&self, thread_id: &str, task: impl Future<Output = Result<T>> + 'static) -> Result<Promise<Result<T>>> {
        Ok(enqueue_on(&self.runtime(thread_id)?.queue, task))
    }

    /// Fill the thread's attachments folder in its write queue: a deletion comes wholly before it, and the folder is then not made again, or
    /// wholly after it and takes what it wrote.
    async fn write_attachment(self: &Rc<Self>, thread_id: &str, write: impl Future<Output = Result<()>> + 'static) -> Result<()> {
        let (files, thread) = (self.clone(), thread_id.to_owned());
        self.enqueue(thread_id, async move {
            if files.deleted.borrow().contains(&thread) {
                return Err(thread_not_found(&thread).into());
            }
            fs::mkdir(&files.attachments_dir(&thread), MkdirOptions::RECURSIVE).await?;
            write.await
        })?
        .await
    }

    /// The highest `seq` any line of the log mentions, ignoring whether the line folds. A corrupt line still occupied a sequence; re-using it
    /// would corrupt the ordering the fold and `/events?after=` depend on, which is worse than skipping one.
    async fn highest_seq_on_disk(&self, thread_id: &str) -> Result<i64> {
        let contents = read_file_or_null(&self.events_path(thread_id)).await?.unwrap_or_default();
        let lines = split_complete_lines(&contents).into_iter().filter_map(|line| json::parse(line).ok());
        Ok(lines.filter_map(|line| line.get("seq").and_then(json::int)).max().unwrap_or(0).max(0))
    }

    /// Read the whole log, truncating at the first line that does not decode.
    ///
    /// An event type this build does not know is **not** such a line: it decodes, it advances `seq`, and the fold ignores it. Only corrupt
    /// JSON, a broken envelope or a sequence that goes backwards truncates.
    async fn read_log(&self, thread_id: &str) -> Result<ThreadTail> {
        let Some(contents) = read_file_or_null(&self.events_path(thread_id)).await? else { return Ok(ThreadTail::default()) };
        let complete_end = contents.rfind('\n').map_or(0, |newline| newline + 1);
        let mut tail = ThreadTail { truncated: complete_end < contents.len(), ..ThreadTail::default() };
        let mut slice_started_at = time::now_ms();
        for line in contents[..complete_end].split_terminator('\n').filter(|line| !line.is_empty()) {
            // A log whose sequences go backwards is corrupt from that point on.
            let Some(event) = decode_line(line).filter(|event| event.seq > tail.seq) else {
                tail.truncated = true;
                break;
            };
            tail.seq = event.seq;
            tail.events.push(Rc::new(event));
            if time::now_ms() - slice_started_at >= DECODE_SLICE_MS {
                yield_to_loop().await;
                slice_started_at = time::now_ms();
            }
        }
        Ok(tail)
    }

    /// The activity an item cursor recorded, read back alone: exactly its line, and only while that line still is the write the cursor saw (the
    /// same `seq`, an activity, the same id). `None` otherwise.
    async fn read_activity_line(&self, thread_id: &str, item_id: &str, position: EventPosition) -> Result<Option<ThreadItem>> {
        let EventPosition { seq, byte_offset, byte_length } = position;
        let window = read_file_window(&self.events_path(thread_id), byte_offset, Some(byte_offset + byte_length)).await?;
        let Some(line) = window.filter(|line| line.bytes.len() as i64 == byte_length) else { return Ok(None) };
        let Some(text) = line.bytes.strip_suffix(b"\n") else { return Ok(None) };
        Ok(decode_line(&buffer::to_utf8(text)).filter(|event| event.seq == seq).and_then(|event| match event.body {
            DomainEventBody::ThreadActivityAppended(payload) if payload.activity.id == item_id => Some(payload.activity.into()),
            _ => None,
        }))
    }

    /// `read_item` over the whole log: its newest write read backwards, a message folded.
    async fn read_item_from_log(&self, thread_id: &str, item_id: &str) -> Result<Option<ThreadItem>> {
        let tail = self.read_log(thread_id).await?;
        for event in tail.events.iter().rev() {
            match &event.body {
                DomainEventBody::ThreadActivityAppended(payload) if payload.activity.id == item_id => {
                    return Ok(Some(payload.activity.clone().into()));
                }
                DomainEventBody::ThreadMessageSent(payload) if payload.message_id == item_id => {
                    // A message id is written once per delta, so the newest row alone is a fragment: rebuild its body without the resident
                    // window discarding earlier deltas. Rewinds still apply through the shared reducer.
                    let state = fold_forward(create_empty_thread_state(), &tail.events, apply_full_history_event).await;
                    return Ok(state.items.iter().find(|item| item.id() == item_id).cloned());
                }
                _ => {}
            }
        }
        Ok(None)
    }

    async fn write_head(&self, head: &ThreadHead) -> Result<()> {
        atomic_write_file(&self.meta_path(&head.id), &format!("{}\n", json::stringify_pretty(head, 2))).await
    }

    // provider session binding

    /// Read `binding.json` once per thread and cache it. An undecodable file is "this thread has no binding", which the orchestrator reads as
    /// "fall back to the head's cursor". One that cannot be read fails and is not cached: the next call reads it again. Neither marks the
    /// thread `error`: a lost binding costs one resume, a lost thread costs the conversation.
    async fn read_binding(&self, thread_id: &str) -> Result<Option<ProviderSessionBinding>> {
        let entry = self.runtime(thread_id)?;
        if let Some(binding) = &*entry.binding.borrow() {
            return Ok(binding.clone());
        }
        let binding = self.read_binding_file(thread_id).await?;
        *entry.binding.borrow_mut() = Some(binding.clone());
        Ok(binding)
    }

    /// `binding.json` off disk, uncached; `None` when absent or undecodable. Fails when it cannot be read.
    async fn read_binding_file(&self, thread_id: &str) -> Result<Option<ProviderSessionBinding>> {
        let raw = read_file_or_null(&self.thread_path(thread_id, BINDING_FILE_NAME)).await?;
        let parsed = raw.and_then(|raw| parse_agent_provider_session_binding(&json::parse(&raw).ok()?));
        Ok(parsed.and_then(|parsed| json::from_value(json::to_value(&parsed)).ok()))
    }

    async fn write_binding(&self, binding: &ProviderSessionBinding) -> Result<()> {
        let contents = format!("{}\n", json::stringify_pretty(&BindingFile { version: 1, binding }, 2));
        atomic_write_file(&self.thread_path(&binding.thread_id, BINDING_FILE_NAME), &contents).await
    }

    // attachments

    /// The directory an id's bytes live in: the owning thread's, or the shared pending dir for the reserved `pending` segment. `None` when the id
    /// does not belong to `thread_id` at all: an id NAMES its thread, so a mismatch is a refusal, never a lookup somewhere else.
    fn dir_for_attachment(&self, thread_id: &str, attachment_id: &str) -> Option<String> {
        let segment = parse_thread_segment_from_attachment_id(attachment_id)?;
        if segment == PENDING_ATTACHMENT_THREAD_SEGMENT {
            return Some(self.pending_dir.clone());
        }
        // A page, MCP App snapshot or image row's image an ANCESTOR kept keeps its ancestor's segment when a fork copies it here (`copy_pages`):
        // it is looked up in this thread's own directory only, so it resolves only once copied, never another thread's file.
        let owned = to_safe_thread_attachment_segment(thread_id).as_ref() == Some(&segment);
        (owned || is_fork_copyable_attachment_id(attachment_id)).then(|| self.attachments_dir(thread_id))
    }

    /// The thread's fold as the host itself would load it: the snapshot folded forward through the log's tail when one is usable, the whole log
    /// only when not. Folding snapshot + tail is folding the whole log, so both answer the same items. The sweep runs this for every thread
    /// right after the gate; a whole-log fold per thread there is the boot cost the lazy reconcile removed.
    async fn fold_for_sweep(self: &Rc<Self>, thread_id: &str) -> Result<ThreadFoldState> {
        if let Some(snapshot) = self.load_fold_snapshot(thread_id).await
            && let Some(base) = restore_fold_state(&snapshot.state)
        {
            let tail = self.read_events_from(thread_id, EventCursor { byte_offset: snapshot.log_bytes, after_seq: snapshot.seq }).await?;
            if !tail.mismatch {
                return Ok(fold_forward(base, &tail.events, apply_domain_event).await);
            }
        }
        Ok(fold_forward(create_empty_thread_state(), &self.read_log(thread_id).await?.events, apply_domain_event).await)
    }

    /// Which of `ids` the thread's log mentions anywhere: one streamed pass over `events.ndjson`, no decode. A published page's reference lives
    /// only in its tool's result, and the fold's activity window forgets a row long before the page stops being part of the conversation, so a
    /// page the fold no longer holds is live while ANY line of the log still names it. Attachment ids are `[a-z0-9_-]`
    /// and never escaped in JSON, so a byte search is exact; a chunk keeps the previous one's tail so an id split across two reads is still
    /// found.
    ///
    /// An id in `as_reference` counts only where the log names it as an image reference's `attachmentId`, in any JSON
    /// escaping: an inline image row's picture stays while its row is in the log, but a pasted image a revert dropped (named only as a message's
    /// `id`) still goes.
    async fn log_mentions(&self, thread_id: &str, ids: &IndexSet<String>, as_reference: &IndexSet<String>) -> Result<IndexSet<String>> {
        const CHUNK_BYTES: usize = 1024 * 1024;
        let mut found = IndexSet::new();
        let Some(longest) = ids.iter().map(String::len).max().map(|longest| longest + REFERENCE_KEY_LOOKBEHIND) else { return Ok(found) };
        // No log at all: nothing names them. Any other failure (EIO, EMFILE, a read cut short) leaves `found` partial, and a page it missed
        // would be deleted for good, so it fails, and the sweep skips this thread.
        let handle = match fs::open(&self.events_path(thread_id), "r").await {
            Ok(handle) => handle,
            Err(error) if error.code() == Some("ENOENT") => return Ok(found),
            Err(error) => return Err(error),
        };
        let scanned = async {
            let (mut position, mut text) = (0, Vec::new());
            loop {
                let chunk = handle.read_up_to(CHUNK_BYTES, Some(position)).await?;
                if chunk.is_empty() {
                    return Ok(());
                }
                position += chunk.len() as i64;
                text.extend_from_slice(&chunk);
                for id in ids {
                    if !found.contains(id) && names_attachment(&text, id, as_reference.contains(id)) {
                        found.insert(id.clone());
                    }
                }
                if found.len() == ids.len() {
                    return Ok(());
                }
                text.drain(..text.len().saturating_sub(longest - 1));
            }
        }
        .await;
        let _ = handle.close().await;
        scanned.map(|()| found)
    }

    /// The published pages and inline images in `entries` the fold does not reference that are past the unreferenced grace (the only ones the
    /// sweep would delete) that the log still names (an image: as an image reference's). Anything younger is kept by the grace anyway, so the
    /// log is read only when one could actually go.
    async fn pages_still_named(
        &self,
        thread_id: &str,
        dir: &str,
        entries: &[String],
        referenced: &IndexSet<String>,
        now_ms: i64,
    ) -> Result<IndexSet<String>> {
        let (mut candidates, mut images) = (IndexSet::new(), IndexSet::new());
        for entry in entries {
            let Some(attachment_id) = parse_attachment_id_from_relative_path(entry).filter(|id| !referenced.contains(id)) else { continue };
            let image = is_image_attachment_id(&attachment_id);
            if !image && !is_html_render_attachment_id(&attachment_id) {
                continue;
            }
            let Ok(stat) = fs::stat(&path::join(&[dir, entry])).await else { continue };
            if now_ms as f64 - stat.mtime_ms() > UNREFERENCED_ATTACHMENT_GRACE_MS as f64 {
                if image {
                    images.insert(attachment_id.clone());
                }
                candidates.insert(attachment_id);
            }
        }
        self.log_mentions(thread_id, &candidates, &images).await
    }

    /// Whether this host's sweeps may touch the thread.
    fn sweeps(&self, thread_id: &str) -> bool {
        self.options.sweep_scope.as_ref().is_none_or(|scope| (scope.owns)(thread_id))
    }

    fn sweeps_suspended(&self) -> bool {
        self.options.sweep_scope.as_ref().is_some_and(|scope| (scope.suspended)())
    }

    fn prune_raw_logs(&self, now_ms: i64) {
        let threads = self.threads.borrow();
        let live_thread_ids = threads.iter().filter(|(_, entry)| entry.raw.borrow().is_some()).map(|(id, _)| id.clone()).collect();
        drop(threads);
        let skip = |thread_id: &str| !self.sweeps(thread_id);
        prune_raw_log_directory(PruneRawLogInput {
            threads_root: &self.threads_dir(),
            live_thread_ids: Some(&live_thread_ids),
            skip: Some(&skip),
            now: Some(&|| now_ms),
        });
    }

    // the store

    async fn append(self: &Rc<Self>, input: AppendInput) -> Result<AppendResult> {
        let AppendInput { thread_id, events, receipt } = input;
        let entry = self.ensure_loaded(&thread_id)?.await;
        if entry.unsettled_tail.get() && !events.is_empty() {
            // Cut a fragment and read where the sequence stands before a byte is written, or fail here, having minted nothing and written
            // nothing, so the caller sees an ordinary failed append.
            entry.log_bytes.set(truncate_torn_tail(&self.events_path(&thread_id)).await?);
            entry.seq.set(self.read_log_end(&thread_id).await?.seq);
            entry.unsettled_tail.set(false);
        }
        let seq_before = entry.seq.get();

        // Each line's position is the log's length before it plus the UTF-8 bytes of every line ahead of it in this batch: bytes, never
        // characters, because a history page is read back by byte range.
        let (mut stamped, mut positions, mut lines) = (Vec::with_capacity(events.len()), Vec::with_capacity(events.len()), String::new());
        let start_offset = entry.log_bytes.get();
        for mut event in events {
            event.seq = entry.seq.get() + 1;
            entry.seq.set(event.seq);
            let line_start = lines.len();
            lines.push_str(&json::stringify(&event));
            lines.push('\n');
            positions.push(EventPosition {
                seq: event.seq,
                byte_offset: start_offset + line_start as i64,
                byte_length: (lines.len() - line_start) as i64,
            });
            stamped.push(Rc::new(event));
        }

        if !stamped.is_empty() {
            let events_path = self.events_path(&thread_id);
            self.deleted.borrow_mut().shift_remove(&thread_id);
            if let Err(error) = self.write_lines(&thread_id, &events_path, &lines).await {
                // A batch that failed never happened (the caller is told so, and nothing was published or receipted), but a failed write may
                // still have landed some or all of it. Roll the log back to where it stood, sequences too: a partial write left in place is a
                // torn fragment the next batch is glued onto. If even that fails, nobody knows what the disk holds: re-derive BOTH counters from
                // the file, as the load does, never `seq_before` (a line that landed would be minted again, a collision `read_log` reads as
                // corruption) and never the advanced one (a hole no index catch-up can ever bridge), flag a fragment it could not cut for the
                // next append, and say so: a log that cannot be rolled back is a failing disk, not a quiet retry.
                match fs::truncate(&events_path, entry.log_bytes.get()).await {
                    Ok(()) => entry.seq.set(seq_before),
                    Err(rollback_error) => {
                        self.resync_from_disk(&thread_id, &entry).await;
                        if let Some(warn) = &self.options.warn {
                            warn(
                                "agent-host: an append failed and its rollback failed too; the thread's counters were re-read from disk",
                                json!({
                                    "threadId": thread_id,
                                    "error": error.message(),
                                    "rollbackError": rollback_error.message(),
                                    "seq": entry.seq.get(),
                                    "logBytes": entry.log_bytes.get(),
                                }),
                            );
                        }
                    }
                }
                return Err(error);
            }
            entry.log_bytes.set(start_offset + lines.len() as i64);
            let now_ms = self.now_ms();
            entry.replay_cursors.borrow_mut().get_or_insert_with(|| ReplayCursorRing::new(now_ms)).note(&positions, now_ms);
        }

        // STRICTLY after the events: a receipt must never exist for events that did not land.
        if let Some(receipt) = receipt {
            let (files, receipt) = (self.clone(), receipt.with_seq(entry.seq.get()));
            let command_id = receipt.command_id.clone();
            // The events are in the log, so the append happened: failing it here would leave them unfolded and unpublished. The receipt stands in
            // memory, and only a restart before the next write forgets it.
            if let Err(error) = self.enqueue_receipt(async move { files.write_receipt(receipt).await }).await
                && let Some(warn) = &self.options.warn
            {
                warn(
                    "agent-host: an append's receipt could not be written",
                    json!({ "threadId": thread_id, "commandId": command_id, "error": error.message() }),
                );
            }
        }

        {
            let mut head = entry.head.borrow_mut();
            for event in &stamped {
                project_head(&mut head, event);
                if let Some(head) = &mut *head {
                    let head = Rc::make_mut(head);
                    head.seq = event.seq;
                    head.updated_at.clone_from(&event.occurred_at);
                }
            }
        }
        entry.events_since_head_save.set(entry.events_since_head_save.get() + stamped.len() as i64);
        if entry.events_since_head_save.get() >= HEAD_CHECKPOINT_EVENTS {
            let head = entry.head.borrow().clone();
            if let Some(head) = head {
                entry.events_since_head_save.set(0);
                // A failed checkpoint costs replay time on the next boot, nothing more: the log is the record.
                let _ = self.write_head(&head).await;
            }
        }

        Ok(AppendResult { seq: entry.seq.get(), events: stamped, positions, log_bytes: entry.log_bytes.get() })
    }

    async fn write_lines(&self, thread_id: &str, events_path: &str, lines: &str) -> Result<()> {
        fs::mkdir(&path::join(&[&self.options.root_dir, "threads", thread_id]), MkdirOptions::RECURSIVE).await?;
        let handle = fs::open_with_mode(events_path, "a", 0o600).await?;
        let written = async {
            handle.write_file(lines).await?;
            handle.sync().await
        }
        .await;
        handle.close().await?;
        written
    }

    async fn read_tail(self: &Rc<Self>, thread_id: &str, after_seq: i64) -> Result<Option<ThreadTail>> {
        let entry = self.ensure_loaded(thread_id)?.await;
        // A reconnect: read from the line after `after_seq` when this process appended it, rather than decoding the whole log. Only a clean read
        // is taken: a moved line (`mismatch`), a malformed or torn one (`truncated`) or a log that does not end where the store's own sequence
        // says falls back to a scan or a snapshot.
        let offset = if entry.error.borrow().is_none() {
            entry.replay_cursors.borrow().as_ref().and_then(|cursors| cursors.offset_of(after_seq.saturating_add(1)))
        } else {
            None
        };
        if let Some(byte_offset) = offset {
            let head_seq = entry.seq.get();
            let from = self.read_events_from(thread_id, EventCursor { byte_offset, after_seq }).await?;
            if !from.mismatch && !from.truncated && from.seq >= head_seq {
                return Ok(Some(ThreadTail { events: from.events, seq: from.seq, truncated: false }));
            }
        }
        // Cap only this fallback scan: a known offset still lets the caller budget the slimmed replay as usual.
        if entry.log_bytes.get() > AGENT_CHAT_REPLAY_PAYLOAD_BUDGET_BYTES {
            return Ok(None);
        }
        let mut tail = self.read_log(thread_id).await?;
        tail.events.retain(|event| event.seq > after_seq);
        Ok(Some(tail))
    }

    async fn read_event_range(&self, thread_id: &str, input: EventByteRange) -> Result<EventRangeResult> {
        assert_safe_thread_id(thread_id)?;
        let EventByteRange { from_byte, to_byte } = input;
        if !is_cursor_count(from_byte) || !is_cursor_count(to_byte) || to_byte < from_byte {
            return Err(Error::range_error(format!("agent-chat: unusable byte range [{from_byte}, {to_byte})")));
        }
        if to_byte == from_byte {
            return Ok(EventRangeResult::default());
        }
        let Some(window) = read_file_window(&self.events_path(thread_id), from_byte, Some(to_byte)).await? else {
            return Ok(EventRangeResult { events: Vec::new(), truncated: true });
        };
        let decoded = decode_window(&window.bytes, from_byte).await;
        Ok(EventRangeResult { events: decoded.events, truncated: decoded.truncated || window.size < to_byte })
    }

    /// `state.json`, a cache of the log, so every doubt answers `None` and the caller folds from byte 0: missing, unreadable, not JSON,
    /// another version or thread, or AHEAD of the log. Written after the append it covers, a snapshot can only trail the log; one that claims
    /// more would make the fold drop every event appended up to its seq.
    async fn load_fold_snapshot(self: &Rc<Self>, thread_id: &str) -> Option<FoldSnapshotFile> {
        if !is_safe_thread_id(thread_id) {
            return None;
        }
        let raw = read_file_or_null(&self.state_path(thread_id)).await.ok()??;
        let snapshot = parse_fold_snapshot_file(json::parse(&raw).ok()?, thread_id)?;
        let entry = self.ensure_loaded(thread_id).ok()?.await;
        (snapshot.seq <= entry.seq.get() && snapshot.log_bytes <= entry.log_bytes.get()).then_some(snapshot)
    }

    /// Serialised NOW, written when the thread's queue gets to it: the caller keeps folding meanwhile, so what lands must be the state as of
    /// `seq`. The queue makes saves land in call order, after every append queued before them. A save the log cannot honour (the thread was
    /// deleted meanwhile, or the claim runs past the log) is dropped rather than written: it must not recreate a deleted thread's directory,
    /// and a load would refuse it anyway.
    fn save_fold_snapshot(self: &Rc<Self>, input: SaveFoldSnapshotInput<'_>) -> Result<Promise<Result<()>>> {
        let SaveFoldSnapshotInput { thread_id, seq, log_bytes, state, extras } = input;
        assert_safe_thread_id(thread_id)?;
        if state.seq != seq {
            // `parse_fold_snapshot_file` refuses such a file, so writing it would be a silent, permanent cache miss: fail where the caller can
            // log it.
            return Err(Error::new(format!("agent-chat: fold snapshot seq {seq} does not match its state's seq {}", state.seq)));
        }
        let snapshot = FoldSnapshotFile {
            version: FOLD_SNAPSHOT_VERSION,
            thread_id: thread_id.to_owned(),
            seq,
            log_bytes,
            written_at: self.clock.now_iso(),
            state: serialize_fold_state(state),
            extras,
        };
        // Compact: a few MB rewritten every 200 events, never read by a human.
        let contents = format!("{}\n", json::stringify(&snapshot));
        let (files, id) = (self.clone(), thread_id.to_owned());
        self.enqueue(thread_id, async move {
            let entry = files.ensure_loaded(&id)?.await;
            if entry.log_bytes.get() == 0 || seq > entry.seq.get() || log_bytes > entry.log_bytes.get() {
                return Ok(());
            }
            atomic_write_file(&files.state_path(&id), &contents).await
        })
    }

    async fn load_head(self: &Rc<Self>, thread_id: &str, options: LoadHeadOptions) -> Result<Option<ThreadHead>> {
        if options.seed_runtime != Some(false) {
            let entry = self.ensure_loaded(thread_id)?.await;
            return Ok(entry.head.borrow().as_deref().cloned());
        }
        let entry = self.runtime(thread_id)?;
        // A seeded entry's head is at least as new as the file (appends advance it between checkpoints), so re-reading `meta.json` over it would
        // roll it back.
        if self.loaded.borrow().contains(thread_id) {
            return Ok(entry.head.borrow().as_deref().cloned());
        }
        Ok(self.read_head_into(thread_id, &entry).await)
    }

    async fn save_head(self: &Rc<Self>, mut head: ThreadHead) -> Result<()> {
        let entry = self.ensure_loaded(&head.id)?.await;
        if entry.head_unread.get() {
            self.read_head_into(&head.id, &entry).await;
            if entry.head_unread.get() {
                let error = entry.error.borrow().clone();
                return Err(Error::new(error.unwrap_or_else(|| "meta.json is unreadable".to_owned())));
            }
        }
        // Only this file holds a fork's strategy, which never changes: a caller whose own read of it failed saves a head without it.
        head.fork_strategy = head.fork_strategy.or_else(|| entry.head.borrow().as_ref().and_then(|stored| stored.fork_strategy.clone()));
        self.write_head(&head).await?;
        // The fold is authoritative: adopt it, and restart the checkpoint counter so the next automatic write is 50 events from here.
        if head.seq > entry.seq.get() {
            entry.seq.set(head.seq);
        }
        *entry.head.borrow_mut() = Some(Rc::new(head));
        entry.events_since_head_save.set(0);
        Ok(())
    }

    /// Field-wise, on the thread's own write queue, so two concurrent writers cannot lose each other's fields. There is no "replace the
    /// binding" call, by construction: that is what erased the cursor from the head.
    async fn upsert_session_binding(&self, input: UpsertSessionBindingInput) -> Result<ProviderSessionBinding> {
        let entry = self.runtime(&input.thread_id)?;
        let existing = self.read_binding(&input.thread_id).await?;
        let merged = merge_session_binding(MergeSessionBindingInput {
            thread_id: &input.thread_id,
            existing: existing.as_ref(),
            patch: &input.patch,
            fallback_adapter: input.adapter,
            now: &self.clock.now_iso(),
        });
        self.write_binding(&merged).await?;
        *entry.binding.borrow_mut() = Some(Some(merged.clone()));
        Ok(merged)
    }

    async fn list_threads(&self) -> Vec<String> {
        let entries = fs::readdir_types(&self.threads_dir()).await.unwrap_or_default();
        let threads = entries.into_iter().filter(|entry| entry.is_directory() && is_safe_thread_id(&entry.name));
        let mut threads: Vec<String> = threads.map(|entry| entry.name).collect();
        threads.sort_unstable();
        threads
    }

    /// Deletes the thread directory, its attachments, its raw log **and its checkpoint refs**. Two orderings matter: the refs go
    /// FIRST, so a failure leaves the thread whole and retryable instead of a directory-less pile of refs, and a failure of the hook aborts the
    /// delete rather than being swallowed.
    async fn delete_thread(self: &Rc<Self>, thread_id: &str) -> Result<()> {
        let entry = self.ensure_loaded(thread_id)?.await;
        let cwd = entry.head.borrow().as_ref().map(|head| head.cwd.clone());
        if let (Some(delete_thread_refs), Some(cwd)) = (&self.options.delete_thread_refs, cwd) {
            delete_thread_refs(DeleteThreadRefsInput { thread_id: thread_id.to_owned(), cwd }).await?;
        }
        self.deleted.borrow_mut().insert(thread_id.to_owned());
        if let Some(raw) = entry.raw.take() {
            raw.close();
        }
        entry.binding.take();
        fs::rm(&path::join(&[&self.options.root_dir, "threads", thread_id]), RmOptions::RECURSIVE_FORCE).await?;
        self.threads.borrow_mut().shift_remove(thread_id);
        self.loaded.borrow_mut().shift_remove(thread_id);
        self.loading.borrow_mut().shift_remove(thread_id);
        // Only once the log is gone: a scan that started before this point publishes nothing, and one that starts after it reads what is left.
        self.tool_output_cache.drop_thread(thread_id);
        Ok(())
    }

    async fn put_attachment(self: &Rc<Self>, input: AttachmentPutInput) -> Result<AttachmentRef> {
        assert_safe_thread_id(&input.thread_id)?;
        let stat = fs::stat(&input.source_path).await?;
        if !stat.is_file() {
            return Err(Error::new("agent-chat: an attachment source must be a regular file"));
        }
        // Bounds are validated against the STAT'd file, never the declared size.
        let size_bytes = stat.size;
        let mime_type = input.mime_type.as_deref().map(|mime_type| str16::trim(mime_type).to_lowercase());
        let image_mime_type = mime_type.clone().filter(|mime_type| SUPPORTED_ATTACHMENT_IMAGE_MIME_TYPES.contains(&mime_type.as_str()));
        let extension = attachment_file_extension(&input.name);
        // The image cap keys on BOTH the declared mime and the extension the host actually stores: the wider of the two claims decides, so
        // neither string alone buys the larger bound.
        let is_image = image_mime_type.is_some() || IMAGE_FILE_EXTENSIONS.contains(&extension.as_str());
        let limit = if is_image { MAX_TURN_IMAGE_BYTES } else { MAX_TURN_FILE_BYTES };
        if size_bytes > limit {
            return Err(Error::new(format!("agent-chat: attachment is {size_bytes} bytes, over the {limit}-byte limit")));
        }

        let Some(id) = create_attachment_id(&input.thread_id, &self.ids.uuid(), Some(&extension)) else {
            return Err(Error::new("agent-chat: thread id cannot be expressed as an attachment segment"));
        };
        let destination = path::join(&[&self.attachments_dir(&input.thread_id), &attachment_file_name(&id)]);
        // COPIED, never hard-linked: an agent editing the delivered file in place must not mutate the retry source.
        let (from, to) = (input.source_path, destination.clone());
        let copy = async move {
            fs::copy_file(&from, &to, 0).await?;
            fs::chmod(&to, 0o600).await
        };
        self.write_attachment(&input.thread_id, copy).await?;

        // `path` is the absolute path the composer names in the prompt. Only the upload reply carries it; `validate` strips it from
        // commands.
        let mut attachment = match image_mime_type {
            Some(mime_type) => AttachmentRef::image(id, input.name, mime_type, size_bytes),
            None => AttachmentRef::file(id, input.name, mime_type, size_bytes),
        };
        match &mut attachment {
            AttachmentRef::Image(image) => image.path = Some(destination),
            AttachmentRef::File(file) => file.path = Some(destination),
            AttachmentRef::Unknown(_) => {}
        }
        Ok(attachment)
    }

    async fn copy_pages(self: &Rc<Self>, from_thread_id: &str, to_thread_id: &str, keep: AttachmentFilter, options: CopyPagesOptions) -> Result<Vec<String>> {
        assert_safe_thread_id(from_thread_id)?;
        assert_safe_thread_id(to_thread_id)?;
        let (from_dir, to_dir) = (self.attachments_dir(from_thread_id), self.attachments_dir(to_thread_id));
        let entries = fs::readdir(&from_dir).await.unwrap_or_default();
        // The images `keep` passes over that the caller would still take where the log names them as an image reference: one read of the log for
        // all.
        let mut maybe = IndexSet::new();
        for entry in &entries {
            if let Some(attachment_id) = parse_attachment_id_from_relative_path(entry)
                && is_image_attachment_id(&attachment_id)
                && !keep(&attachment_id)
                && options.or_logged_image.as_ref().is_some_and(|or_logged_image| or_logged_image(&attachment_id))
            {
                maybe.insert(attachment_id);
            }
        }
        let logged = self.log_mentions(from_thread_id, &maybe, &maybe).await?;
        let mut copied = Vec::new();
        for entry in entries {
            let Some(attachment_id) = parse_attachment_id_from_relative_path(&entry) else { continue };
            if !is_fork_copyable_attachment_id(&attachment_id) || !(keep(&attachment_id) || logged.contains(&attachment_id)) {
                continue;
            }
            let source = path::join(&[&from_dir, &entry]);
            if !fs::lstat(&source).await.is_ok_and(|stat| stat.is_file()) {
                continue;
            }
            let destination = path::join(&[&to_dir, &entry]);
            let copy = async move {
                fs::copy_file(&source, &destination, fs::constants::COPYFILE_EXCL).await?;
                fs::chmod(&destination, 0o600).await
            };
            match self.write_attachment(to_thread_id, copy).await {
                Err(error) if error.code() != Some("EEXIST") => return Err(error),
                _ => copied.push(attachment_id),
            }
        }
        Ok(copied)
    }

    async fn resolve_attachment(&self, thread_id: &str, attachment_id: &str) -> Result<String> {
        assert_safe_thread_id(thread_id)?;
        let Some(dir) = self.dir_for_attachment(thread_id, attachment_id) else {
            return Err(Error::new("agent-chat: attachment does not belong to this thread"));
        };
        let file = find_attachment_file(&dir, attachment_id).await;
        file.ok_or_else(|| Error::new("agent-chat: attachment not found (removed or expired)"))
    }

    async fn prune_attachments(self: &Rc<Self>, input: PruneAttachmentsInput) {
        // A retiring host's scheduled sweep does not run (its owned threads' own prunes still do).
        if input.thread_id.is_none() && self.sweeps_suspended() {
            return;
        }
        let now_ms = input.now.map_or_else(|| self.now_ms(), |now| now.ms().unwrap_or_default());
        // `pending`-segment uploads and `.part` files: nothing references them by construction, so the age bounds are the whole rule.
        sweep_directory(&self.pending_dir, now_ms, |_| false).await;

        // The host-wide raw-log ceiling rides the same schedule: it is the only bound above the per-thread rotation, and it cannot live inside
        // a single thread's writer.
        if input.thread_id.is_none() {
            self.prune_raw_logs(now_ms);
        }

        let mut targets = match input.thread_id {
            Some(thread_id) => vec![thread_id],
            None => self.list_threads().await,
        };
        targets.retain(|thread_id| self.sweeps(thread_id));
        for thread_id in targets {
            // One unreadable thread never stops the sweep of the others.
            let _ = self.prune_thread_attachments(&thread_id, now_ms).await;
            // One thread at a time, with the loop breathing in between.
            yield_to_loop().await;
        }
    }

    async fn prune_thread_attachments(self: &Rc<Self>, thread_id: &str, now_ms: i64) -> Result<()> {
        let dir = self.attachments_dir(thread_id);
        // Only a stored attachment needs a verdict (`.part` files go by age alone), so a thread with none is never read at all.
        let entries = fs::readdir(&dir).await.unwrap_or_default();
        let needs_verdict = entries.iter().any(|entry| !entry.ends_with(".part") && parse_attachment_id_from_relative_path(entry).is_some());
        let mut referenced = IndexSet::new();
        if needs_verdict {
            // The retained set is recomputed from the SURVIVING items, which is what makes this correct after a revert truncated the thread.
            referenced = referenced_attachment_ids(&self.fold_for_sweep(thread_id).await?);
            referenced.extend(self.pages_still_named(thread_id, &dir, &entries, &referenced, now_ms).await?);
        }
        sweep_directory(&dir, now_ms, |id| referenced.contains(id)).await;
        Ok(())
    }

    fn log_raw_frame(&self, thread_id: &str, frame: &Value) {
        if self.deleted.borrow().contains(thread_id) {
            return;
        }
        let Ok(entry) = self.runtime(thread_id) else { return };
        // One writer per thread: two writers rotating the same file race.
        let mut raw = entry.raw.borrow_mut();
        let raw = raw.get_or_insert_with(|| {
            RawFrameLog::new(RawLogOptions {
                file_path: self.thread_path(thread_id, "raw.ndjson"),
                home_dirs: self.options.home_dirs.clone(),
            })
        });
        raw.write(frame);
    }

    /// Every queue as it stands: each thread's, then the receipts'.
    async fn settle_queues(&self) {
        let mut queues: Vec<Promise<()>> = self.threads.borrow().values().map(|entry| entry.queue.borrow().clone()).collect();
        queues.push(self.receipt_queue.borrow().clone());
        for queue in queues {
            queue.await;
        }
    }

    async fn drain(&self) {
        self.settle_queues().await;
        let entries: Vec<Rc<ThreadRuntime>> = self.threads.borrow().values().cloned().collect();
        for entry in entries {
            let raw = entry.raw.borrow().clone();
            if let Some(raw) = raw {
                raw.flush();
            }
        }
        // A queued write may have enqueued another; settle once more so `drain` is the seam a test can wait on instead of sleeping.
        self.settle_queues().await;
    }

    async fn sweep_startup(&self) {
        if self.sweeps_suspended() {
            return;
        }
        let now_ms = self.now_ms();
        sweep_directory(&self.pending_dir, now_ms, |_| false).await;
        self.prune_raw_logs(now_ms);
        // Partials need no event-log reference scan. Keep every completed file; the scheduled deep sweep will fold histories and collect true
        // orphans.
        for thread_id in self.list_threads().await {
            if self.sweeps(&thread_id) {
                sweep_directory(&self.attachments_dir(&thread_id), now_ms, |_| true).await;
            }
        }
    }

    async fn read_thread_read_only(&self, thread_id: &str) -> Result<Option<ForeignThreadRead>> {
        assert_safe_thread_id(thread_id)?;
        let Some(raw) = read_file_or_null(&self.meta_path(thread_id)).await? else { return Ok(None) };
        let head = json::parse(&raw).ok().and_then(|decoded| decode_head(&decoded));
        let tail = self.read_log(thread_id).await?;
        let binding = self.read_binding_file(thread_id).await.unwrap_or(None);
        Ok(Some(ForeignThreadRead { head, binding, events: tail.events, truncated: tail.truncated }))
    }

    fn drop_idle_replay_cursors(&self, now_ms: Option<i64>) -> i64 {
        let now_ms = now_ms.unwrap_or_else(|| self.now_ms());
        let mut dropped = 0;
        for entry in self.threads.borrow().values() {
            let mut cursors = entry.replay_cursors.borrow_mut();
            if cursors.as_ref().is_some_and(|cursors| now_ms - cursors.last_noted_at_ms >= REPLAY_CURSOR_IDLE_MS) {
                *cursors = None;
                dropped += 1;
            }
        }
        dropped
    }

    fn close(&self) {
        for timer in [&self.sweep_timer, &self.replay_cursor_timer] {
            if let Some(timer) = timer.take() {
                timer.clear();
            }
        }
        for entry in self.threads.borrow().values() {
            if let Some(raw) = entry.raw.take() {
                raw.close();
            }
            entry.replay_cursors.take();
        }
        self.tool_output_cache.clear();
    }

    async fn read_item(&self, thread_id: &str, item_id: &str) -> Result<Option<ThreadItem>> {
        assert_safe_thread_id(thread_id)?;
        match self.tool_output_cache.item_write(thread_id, item_id).await? {
            ItemWrite::None => return Ok(None),
            ItemWrite::Activity { seq, byte_offset, byte_length, .. } => {
                let activity = self.read_activity_line(thread_id, item_id, EventPosition { seq, byte_offset, byte_length }).await?;
                if activity.is_some() {
                    return Ok(activity);
                }
                // Not the line the cursor recorded: the log decides, and the cursor starts over on the next read.
                self.tool_output_cache.forget_item(thread_id, item_id).await?;
            }
            ItemWrite::Message => {}
        }
        self.read_item_from_log(thread_id, item_id).await
    }
}

/// `rt::spawn` of work that holds the store.
macro_rules! run {
    ($store:expr, |$files:ident $(, $owned:ident)*| $work:expr) => {{
        let $files = $store.0.clone();
        $(let $owned = $owned.to_owned();)*
        rt::spawn(async move { $work })
    }};
}

impl ThreadStore for FileThreadStore {
    fn append(&self, input: AppendInput) -> Promise<Result<AppendResult>> {
        run!(self, |files| {
            let thread_id = input.thread_id.clone();
            let append = { let files = files.clone(); async move { files.append(input).await } };
            files.enqueue(&thread_id, append)?.await
        })
    }
    fn read_tail(&self, thread_id: &str, after_seq: i64) -> Promise<Result<Option<ThreadTail>>> {
        run!(self, |files, thread_id| files.read_tail(&thread_id, after_seq).await)
    }
    fn read_all(&self, thread_id: &str) -> Promise<Result<ThreadTail>> {
        run!(self, |files, thread_id| {
            files.ensure_loaded(&thread_id)?.await;
            files.read_log(&thread_id).await
        })
    }
    fn read_events_from(&self, thread_id: &str, input: EventCursor) -> Promise<Result<EventsFromResult>> {
        run!(self, |files, thread_id| files.read_events_from(&thread_id, input).await)
    }
    fn read_event_range(&self, thread_id: &str, input: EventByteRange) -> Promise<Result<EventRangeResult>> {
        run!(self, |files, thread_id| files.read_event_range(&thread_id, input).await)
    }
    fn last_seq(&self, thread_id: &str) -> Promise<Result<i64>> {
        run!(self, |files, thread_id| Ok(files.ensure_loaded(&thread_id)?.await.seq.get()))
    }
    fn load_fold_snapshot(&self, thread_id: &str) -> Promise<Result<Option<FoldSnapshotFile>>> {
        run!(self, |files, thread_id| Ok(files.load_fold_snapshot(&thread_id).await))
    }
    fn save_fold_snapshot(&self, input: SaveFoldSnapshotInput<'_>) -> Promise<Result<()>> {
        self.0.save_fold_snapshot(input).unwrap_or_else(|error| Promise::resolved(Err(error)))
    }
    fn load_head(&self, thread_id: &str, options: LoadHeadOptions) -> Promise<Result<Option<ThreadHead>>> {
        run!(self, |files, thread_id| files.load_head(&thread_id, options).await)
    }
    fn save_head(&self, head: &ThreadHead) -> Promise<Result<()>> {
        run!(self, |files, head| {
            let thread_id = head.id.clone();
            let save = { let files = files.clone(); async move { files.save_head(head).await } };
            files.enqueue(&thread_id, save)?.await
        })
    }
    fn load_binding(&self, thread_id: &str) -> Promise<Result<Option<ProviderSessionBinding>>> {
        run!(self, |files, thread_id| files.read_binding(&thread_id).await)
    }
    fn upsert_session_binding(&self, input: UpsertSessionBindingInput) -> Promise<Result<ProviderSessionBinding>> {
        run!(self, |files| {
            let thread_id = input.thread_id.clone();
            let upsert = { let files = files.clone(); async move { files.upsert_session_binding(input).await } };
            files.enqueue(&thread_id, upsert)?.await
        })
    }
    fn list_threads(&self) -> Promise<Result<Vec<String>>> {
        run!(self, |files| Ok(files.list_threads().await))
    }
    fn delete_thread(&self, thread_id: &str) -> Promise<Result<()>> {
        run!(self, |files, thread_id| {
            let delete = { let (files, thread_id) = (files.clone(), thread_id.clone()); async move { files.delete_thread(&thread_id).await } };
            files.enqueue(&thread_id, delete)?.await
        })
    }
    fn get_receipt(&self, command_id: &str) -> Promise<Result<Option<CommandReceipt>>> {
        run!(self, |files, command_id| {
            let loader = files.clone();
            files.enqueue_receipt(async move { loader.load_receipts().await }).await?;
            let receipt = files.receipts.borrow().index.get(&command_id).cloned();
            Ok(receipt)
        })
    }
    fn put_receipt(&self, receipt: CommandReceipt) -> Promise<Result<()>> {
        let files = self.0.clone();
        self.0.enqueue_receipt(async move { files.write_receipt(receipt).await })
    }
    fn put_attachment(&self, input: AttachmentPutInput) -> Promise<Result<AttachmentRef>> {
        run!(self, |files| files.put_attachment(input).await)
    }
    fn resolve_attachment(&self, thread_id: &str, attachment_id: &str) -> Promise<Result<String>> {
        run!(self, |files, thread_id, attachment_id| files.resolve_attachment(&thread_id, &attachment_id).await)
    }
    fn copy_pages(
        &self,
        from_thread_id: &str,
        to_thread_id: &str,
        keep: AttachmentFilter,
        options: CopyPagesOptions,
    ) -> Option<Promise<Result<Vec<String>>>> {
        Some(run!(self, |files, from_thread_id, to_thread_id| files.copy_pages(&from_thread_id, &to_thread_id, keep, options).await))
    }
    fn prune_attachments(&self, input: PruneAttachmentsInput) -> Promise<Result<()>> {
        run!(self, |files| {
            files.prune_attachments(input).await;
            Ok(())
        })
    }
    fn log_raw_frame(&self, thread_id: &str, frame: &Value) {
        self.0.log_raw_frame(thread_id, frame);
    }
    fn drain(&self) -> Promise<Result<()>> {
        run!(self, |files| {
            files.drain().await;
            Ok(())
        })
    }
}

impl AgentThreadStore for FileThreadStore {
    fn thread_error(&self, thread_id: &str) -> Option<String> {
        self.0.threads.borrow().get(thread_id)?.error.borrow().clone()
    }
    fn reread_thread(&self, thread_id: &str) -> Promise<Option<String>> {
        let Some(entry) = self.0.threads.borrow().get(thread_id).cloned() else { return Promise::resolved(None) };
        if let Some(rereading) = &*entry.rereading.borrow() {
            return rereading.clone();
        }
        if !entry.read_failed.get() {
            return Promise::resolved(entry.error.borrow().clone());
        }
        let (files, thread_id, reread) = (self.0.clone(), thread_id.to_owned(), entry.clone());
        let read = enqueue_on(&entry.queue, async move {
            // `rereading` is this read before it can end.
            rt::promise::after_microtasks(1).await;
            // Deleted while this waited, or not loaded yet: the load reads the files itself.
            let current = files.threads.borrow().get(&thread_id).is_some_and(|current| Rc::ptr_eq(current, &reread));
            let loaded = files.loaded.borrow().contains(&thread_id);
            if current && loaded {
                files.load_runtime(&thread_id, &reread).await;
            }
            reread.rereading.take();
            reread.error.borrow().clone()
        });
        *entry.rereading.borrow_mut() = Some(read.clone());
        read
    }
    fn pending_attachments_dir(&self) -> Option<String> {
        Some(self.0.pending_dir.clone())
    }
    fn read_item(&self, thread_id: &str, item_id: &str) -> Promise<Result<Option<ThreadItem>>> {
        run!(self, |files, thread_id, item_id| files.read_item(&thread_id, &item_id).await)
    }
    fn read_tool_output(&self, thread_id: &str, item_id: &str) -> Promise<Result<Option<ThreadItemOutputResponse>>> {
        run!(self, |files, thread_id, item_id| {
            assert_safe_thread_id(&thread_id)?;
            // One whole read of the log, the route's answer when no window is asked for: the item's newest write names the call, and every
            // chunk of it is joined from the same events.
            Ok(join_tool_output(&files.read_log(&thread_id).await?.events, &item_id))
        })
    }
    fn read_tool_output_window(
        &self,
        thread_id: &str,
        item_id: &str,
        window: ThreadItemOutputWindowQuery,
    ) -> Promise<Result<Option<ThreadItemOutputWindowResponse>>> {
        match assert_safe_thread_id(thread_id) {
            Ok(()) => {
                let files = self.0.clone();
                let answer = files.tool_output_cache.window(thread_id, item_id, window);
                // The scan needs the store: hold it to the answer.
                rt::spawn(async move {
                    let answer = answer.await;
                    drop(files);
                    answer
                })
            }
            Err(error) => Promise::resolved(Err(error)),
        }
    }
    fn read_thread_read_only(&self, thread_id: &str) -> Promise<Result<Option<ForeignThreadRead>>> {
        run!(self, |files, thread_id| files.read_thread_read_only(&thread_id).await)
    }
    fn refresh_receipts(&self) -> Promise<Result<()>> {
        let files = self.0.clone();
        self.0.enqueue_receipt(async move { files.merge_receipts_from_disk().await })
    }
    fn sweep_startup(&self) -> Promise<Result<()>> {
        run!(self, |files| {
            files.sweep_startup().await;
            Ok(())
        })
    }
    fn drop_idle_replay_cursors(&self, now_ms: Option<i64>) -> i64 {
        self.0.drop_idle_replay_cursors(now_ms)
    }
    fn close(&self) {
        self.0.close();
    }
}

#[cfg(test)]
#[path = "index_foreign_test.rs"]
mod index_foreign_test;
#[cfg(test)]
#[path = "store_positions_test.rs"]
mod store_positions_test;
#[cfg(test)]
#[path = "store_snapshot_test.rs"]
mod store_snapshot_test;
#[cfg(test)]
#[path = "store_test.rs"]
mod store_test;
#[cfg(test)]
mod store_testing;
