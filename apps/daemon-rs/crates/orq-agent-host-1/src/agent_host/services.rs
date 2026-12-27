//! Port of apps/daemon/src/agent-host/services.ts
//!
//! Agent host: the internal service seams every host package codes against (spec §3.1, §3.3, §5.1, §5.4, §5.6, §6.3, §6.4).
//!
//! Interfaces only, so a package can be built and tested against a fake before its neighbour exists. The adapters see only
//! `AdapterContext`.
//!
//! **Calls start at once**, as [`AgentAdapter`](orq_agent_host_boxes_1::agent_host::adapter::AgentAdapter)'s do. A method that answers a
//! [`Promise`] has done everything up to its first wait when it returns (an append has its place in the thread's queue), and runs to its
//! end whether or not the promise is awaited or a deadline gave up on it. An implementer keeps a `Weak` of itself, or `Rc`s of its state,
//! and answers with `rt::spawn`.
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    AgentAdapterId, AttachmentRef, BackgroundLiveness, Checkpoint, CheckpointFile, CheckpointStatus, CommandReceipt, CommandReceiptError,
    CommandReceiptStatus, DomainEvent, FoldSnapshotFile, ProviderSessionBinding, ProviderSessionBindingPatch, ProviderSnapshot, RuntimeEvent,
    ThreadFoldState, ThreadHead,
};
use rt::date::Date;
use rt::events::Subscription;
use rt::{Promise, Result};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::rc::Rc;

pub use orq_agent_host_boxes_1::agent_host::adapter::{Clock, IdGen};

// ThreadStore (§5.1)

/// An event as it is handed to the store: everything but the sequence, which only the store may assign. Its `seq` means nothing (0 by
/// convention); [`ThreadStore::append`] overwrites it.
pub type AppendableDomainEvent = DomainEvent;

/// Where one event's line sits in `events.ndjson`: `byte_offset` is the file's length before the line, `byte_length` the line's UTF-8
/// bytes INCLUDING its newline, so the next line starts at `byte_offset + byte_length`. Bytes, never characters: a history page is read
/// back by byte range.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EventPosition {
    pub seq: i64,
    pub byte_offset: i64,
    pub byte_length: i64,
}

/// [`ThreadStore::append`]'s answer.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct AppendResult {
    /// The sequence the last appended event landed at.
    pub seq: i64,
    /// The events as persisted, with their sequences stamped.
    pub events: Vec<Rc<DomainEvent>>,
    /// `positions[i]` describes `events[i]`'s line in `events.ndjson`.
    pub positions: Vec<EventPosition>,
    /// Byte length of `events.ndjson` right after this append.
    pub log_bytes: i64,
}

/// [`ThreadStore::read_events_from`]'s answer.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct EventsFromResult {
    pub events: Vec<Rc<DomainEvent>>,
    pub positions: Vec<EventPosition>,
    /// The log was cut at a malformed line (same meaning as [`ThreadTail::truncated`]).
    pub truncated: bool,
    /// Highest seq decoded.
    pub seq: i64,
    /// Byte length of the log consumed (offset just past the last decoded line).
    pub log_bytes: i64,
    /// True when the log at `byte_offset` does not start with seq `after_seq + 1` (or is shorter than `byte_offset`): the caller's cursor
    /// is stale and it must re-read from byte 0. `events` is then empty.
    pub mismatch: bool,
}

/// [`ThreadStore::read_tail`]'s and [`ThreadStore::read_all`]'s answer.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ThreadTail {
    /// Events strictly after the requested sequence, in order.
    pub events: Vec<Rc<DomainEvent>>,
    /// The thread's current head sequence.
    pub seq: i64,
    /// True when the log was truncated at a malformed line rather than read whole (§5.1). The caller must answer a snapshot, not a replay.
    pub truncated: bool,
}

/// [`ThreadStore::read_event_range`]'s answer.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct EventRangeResult {
    pub events: Vec<Rc<DomainEvent>>,
    pub truncated: bool,
}

/// What [`ThreadStore::put_attachment`] claims.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AttachmentPutInput {
    pub thread_id: String,
    /// Original filename; sanitised into the stored id by the store.
    pub name: String,
    pub mime_type: Option<String>,
    /// Absolute path of a file already on disk, which is COPIED, never linked.
    pub source_path: String,
}

/// Host updates (spec 2026-11-01 P2.3 R16): a thread another host serves, read off disk with no write and no cache entry
/// (`AgentThreadStore::read_thread_read_only`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ForeignThreadRead {
    pub head: Option<ThreadHead>,
    pub binding: Option<ProviderSessionBinding>,
    /// Every complete line that decodes, in order; a trailing line still being written is left out.
    pub events: Vec<Rc<DomainEvent>>,
    pub truncated: bool,
}

/// A [`CommandReceipt`] before its append: TS's `Omit<CommandReceipt, "seq">`.
#[derive(Clone, Debug, PartialEq)]
pub struct AppendReceipt {
    pub command_id: String,
    pub thread_id: String,
    pub status: CommandReceiptStatus,
    pub accepted_at: String,
    pub error: Option<CommandReceiptError>,
}
impl AppendReceipt {
    /// `{ ...receipt, seq }`.
    pub fn with_seq(self, seq: i64) -> CommandReceipt {
        let Self { command_id, thread_id, status, accepted_at, error } = self;
        let origin = rt::Origin::ordered(&["commandId", "threadId", "status", "acceptedAt", "error", "seq"]);
        CommandReceipt { command_id, thread_id, seq, status, accepted_at, error, origin }
    }
}

/// What [`ThreadStore::append`] appends.
#[derive(Clone, Debug, PartialEq)]
pub struct AppendInput {
    pub thread_id: String,
    pub events: Vec<AppendableDomainEvent>,
    pub receipt: Option<AppendReceipt>,
}

/// Where [`ThreadStore::read_events_from`] starts.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct EventCursor {
    pub byte_offset: i64,
    pub after_seq: i64,
}

/// What [`ThreadStore::read_event_range`] reads: `[from_byte, to_byte)`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct EventByteRange {
    pub from_byte: i64,
    pub to_byte: i64,
}

/// What [`ThreadStore::save_fold_snapshot`] writes. The state is borrowed: the store serialises it before the call returns, so what lands
/// is the state as of the call, however far the caller folds on.
#[derive(Clone, Debug)]
pub struct SaveFoldSnapshotInput<'a> {
    pub thread_id: &'a str,
    pub seq: i64,
    pub log_bytes: i64,
    pub state: &'a ThreadFoldState,
    pub extras: Option<Map<String, Value>>,
}

/// [`ThreadStore::load_head`]'s options.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LoadHeadOptions {
    /// `Some(false)`: the metadata-only read. `None` is `true`.
    pub seed_runtime: Option<bool>,
}

/// What [`ThreadStore::upsert_session_binding`] merges.
#[derive(Clone, Debug, PartialEq)]
pub struct UpsertSessionBindingInput {
    pub thread_id: String,
    /// Used only when there is no binding yet: a binding always names one.
    pub adapter: AgentAdapterId,
    pub patch: ProviderSessionBindingPatch,
}

/// Selects attachment ids, for [`ThreadStore::copy_pages`].
pub type AttachmentFilter = Rc<dyn Fn(&str) -> bool>;

/// [`ThreadStore::copy_pages`]'s options.
#[derive(Clone, Default)]
pub struct CopyPagesOptions {
    /// An image `keep` passed over is copied too when this selects it AND the parent's log names it as an image reference's `attachmentId`:
    /// the row that showed it, past the fold's window (a pasted upload no row shows is named only as a message's).
    pub or_logged_image: Option<AttachmentFilter>,
}

/// [`ThreadStore::prune_attachments`]'s input.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PruneAttachmentsInput {
    /// Only this thread's; `None`: every thread's.
    pub thread_id: Option<String>,
    pub now: Option<Date>,
}

/// The thread store owns `<appdir>/daemon/agent/`, and is used as `Rc<dyn ThreadStore>`.
///
/// Two invariants it must keep, both from §5.1:
/// - `seq` is **per thread** and monotonic. There is no global ordering to wait on, because subscriptions are per thread anyway.
/// - the receipt is written **in the same step** that appends the events, so a receipt never exists for events that did not land.
pub trait ThreadStore {
    /// Append events and, atomically with them, the command receipt. Answers the stamped events so the caller can publish exactly what was
    /// persisted.
    fn append(&self, input: AppendInput) -> Promise<Result<AppendResult>>;
    /// Events after `after_seq`, or `None` when finding them would require an oversized log scan (§6.3).
    fn read_tail(&self, thread_id: &str, after_seq: i64) -> Promise<Result<Option<ThreadTail>>>;
    /// The whole log, for a cold fold. Truncates at a malformed line.
    fn read_all(&self, thread_id: &str) -> Promise<Result<ThreadTail>>;
    /// The log from a recorded cursor (a fold snapshot's or the index's) to its end, with every event's position. The line at `byte_offset`
    /// must carry `after_seq + 1`; anything else answers `mismatch` and the caller re-reads from byte 0.
    fn read_events_from(&self, thread_id: &str, input: EventCursor) -> Promise<Result<EventsFromResult>>;
    /// Events whose lines lie in `[from_byte, to_byte)`. Both are line boundaries the index recorded.
    fn read_event_range(&self, thread_id: &str, input: EventByteRange) -> Promise<Result<EventRangeResult>>;
    /// The thread's last seq once loaded: `meta.json` + the log's last line, no fold.
    fn last_seq(&self, thread_id: &str) -> Promise<Result<i64>>;
    /// Current byte length of `events.ndjson` (0 when absent).
    fn log_length(&self, thread_id: &str) -> Promise<Result<i64>>;
    /// `state.json`, the fold snapshot (A2). A cache of the log, never an authority: parsed and validated; `None` when missing, corrupt, of
    /// another version or of another thread. The real store never fails here.
    fn load_fold_snapshot(&self, thread_id: &str) -> Promise<Result<Option<FoldSnapshotFile>>>;
    /// Atomic (tmp + rename), 0600, on the thread's write queue.
    fn save_fold_snapshot(&self, input: SaveFoldSnapshotInput<'_>) -> Promise<Result<()>>;
    /// `meta.json`, or `None` when the thread does not exist or does not parse. `seed_runtime: Some(false)` is the metadata-only path the
    /// boot reconcile and the stop handover decide on: it must not inspect `events.ndjson` merely to decide whether a thread needs any work.
    /// A thread the store has already seeded answers its in-memory head, which is at least as new as the file.
    fn load_head(&self, thread_id: &str, options: LoadHeadOptions) -> Promise<Result<Option<ThreadHead>>>;
    /// Atomic (tmp + rename). Called every 50 events and on turn end (§5.1).
    fn save_head(&self, head: &ThreadHead) -> Promise<Result<()>>;
    /// `binding.json`, or `None` when the thread has none or it does not decode (§8: a missing binding means "use the head's cursor").
    fn load_binding(&self, thread_id: &str) -> Promise<Result<Option<ProviderSessionBinding>>>;
    /// The ONE writer of the provider-session binding, and the reason the resume cursor cannot be lost: every write is field-wise, an absent
    /// field means unchanged and a null one means cleared (§3.3, §4.1). Answers the merged binding as it was persisted.
    fn upsert_session_binding(&self, input: UpsertSessionBindingInput) -> Promise<Result<ProviderSessionBinding>>;
    /// Every thread id with a directory on disk.
    fn list_threads(&self) -> Promise<Result<Vec<String>>>;
    /// Delete the thread directory, its attachments and every checkpoint ref under its prefix. A closed tab whose record is gone is gone
    /// (§6.1).
    fn delete_thread(&self, thread_id: &str) -> Promise<Result<()>>;
    /// The recorded receipt for a `command_id`, or `None`.
    fn get_receipt(&self, command_id: &str) -> Promise<Result<Option<CommandReceipt>>>;
    /// Record a receipt outside an append (a rejection that produced no events).
    fn put_receipt(&self, receipt: CommandReceipt) -> Promise<Result<()>>;
    /// Claim an uploaded file into the thread's attachment namespace. Copies, never hard-links, because an agent editing the delivered file
    /// in place must not mutate the retry source (§6.3). Bounds are validated against the **stat'd** file, not the declared size. Answers
    /// the ref with `path`, the absolute destination, for the upload reply (§7.4).
    fn put_attachment(&self, input: AttachmentPutInput) -> Promise<Result<AttachmentRef>>;
    /// Absolute path for an attachment id owned by this thread: one its own segment names, or a published page / MCP App snapshot (`-html`)
    /// or an image row's image a fork copied into its own directory from an ancestor ([`Self::copy_pages`]).
    fn resolve_attachment(&self, thread_id: &str, attachment_id: &str) -> Promise<Result<String>>;
    /// Thread lineage (spec 2026-10-14 §6): copy the `-html` attachments (agent pages, MCP App snapshots) and image attachments (inline image
    /// rows, design 2026-11-10 §9) of `from_thread_id` that `keep` selects into `to_thread_id`'s own directory under the SAME ids: the
    /// forked child's replayed rows name them as the parent's did. The child then holds its own copies: its sweep keeps what its rows name,
    /// and deleting the parent breaks nothing. Regular files only; an existing copy is left as is. Answers the ids copied.
    ///
    /// Optional: `None` from a store without it, which then did nothing.
    fn copy_pages(&self, _from_thread_id: &str, _to_thread_id: &str, _keep: AttachmentFilter, _options: CopyPagesOptions) -> Option<Promise<Result<Vec<String>>>> {
        None
    }
    /// Sweep: `pending`-segment uploads after 24 h, `.part` files after 1 h, and attachments referenced only by messages a revert truncated
    /// (§5.5).
    fn prune_attachments(&self, input: PruneAttachmentsInput) -> Promise<Result<()>>;
    /// Raw-frame writer for `AdapterContext::log_raw_frame`. Best-effort, non-blocking.
    fn log_raw_frame(&self, thread_id: &str, frame: &Value);
    /// Flush every pending writer. The drain seam every test waits on (§9).
    fn drain(&self) -> Promise<Result<()>>;
}

// Ingestion (§5.1 ingestion rules, §5.6 batching)

/// [`Ingestion::drain`]'s options.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct IngestionDrainOptions {
    /// The host's teardown: also release what is held back from a stream, the masked tail of a session-tool secret's possible start (design
    /// 2026-10-14 §5), since no later chunk will come in this process. TS `final`.
    pub final_: bool,
}

/// The runtime → domain hop. This is where the §5.1 ingestion rules live, so no adapter decides which runtime event becomes what.
///
/// Batching is a **write** reducer, not just a wire one (§5.6): assistant, reasoning and plan deltas buffer per message and flush every
/// 250 ms or 8 KB, whichever first, preferring a paragraph or closed-fence boundary. It sits upstream of `events.ndjson`, so a
/// token-by-token provider becomes a few appended events per second per message.
pub trait Ingestion {
    /// Translate one runtime event into zero or more domain events. Buffered output is not returned here: it is emitted through the flush
    /// hooks.
    fn ingest(&self, event: Rc<RuntimeEvent>) -> Promise<Result<()>>;
    /// Flush and finalise the buffered assistant and reasoning text for a turn. Two call sites are **mandatory rather than opportunistic**
    /// (§5.6): a `request.opened` and a blocking `user-input.requested`, or the approval banner appears above text the agent had already
    /// produced.
    fn flush_turn(&self, thread_id: &str, turn_id: Option<&str>) -> Promise<Result<()>>;
    /// Close the active reasoning segment. Called on a tool `item.started`, or post-tool thinking is appended to a block that already sits
    /// above the tool row (§5.6).
    fn finalize_reasoning(&self, thread_id: &str, turn_id: Option<&str>) -> Promise<Result<()>>;
    /// Flush every buffer for a thread (turn settled, session exited).
    fn flush_thread(&self, thread_id: &str) -> Promise<Result<()>>;
    /// Release every in-memory structure ingestion holds for a thread, without flushing: the thread is gone (`delete_thread`) or its tab was
    /// closed.
    ///
    /// Ingestion keeps per-thread segment, buffer, phase and dedupe state, some of which grows once per activity, and the host is designed to
    /// run for weeks across deploys, so a thread whose record is gone must not stay resident. Idempotent, and safe to call for a thread
    /// ingestion never saw.
    fn forget(&self, thread_id: &str) -> Promise<Result<()>>;
    /// Flush everything. The drain seam every test waits on instead of sleeping (§9).
    fn drain(&self, options: IngestionDrainOptions) -> Promise<Result<()>>;
}

// Checkpoints (§5.4, §5.5)

/// [`CheckpointService::capture_baseline`]'s answer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CaptureResult {
    pub turn_count: i64,
    pub r#ref: String,
    pub status: CheckpointStatus,
    /// Why the capture or the diff was not clean, for the `checkpoint.capture.failed` activity's payload (§5.4). Present with
    /// `status: "error"` (the capture itself failed) and also with `status: "ready"` when only the diff summary was unavailable. Absent on a
    /// clean capture, which is the `checkpoint.captured` case.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// [`CheckpointService::capture_turn_end`]'s answer: a [`CaptureResult`] and what the turn changed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TurnDiffSummary {
    #[serde(flatten)]
    pub capture: CaptureResult,
    pub turn_id: Option<String>,
    pub files: Vec<CheckpointFile>,
    pub assistant_message_id: Option<String>,
    pub completed_at: String,
}
/// `summary.turn_count`, `.ref`, `.status`, `.detail`.
impl std::ops::Deref for TurnDiffSummary {
    type Target = CaptureResult;
    fn deref(&self) -> &CaptureResult {
        &self.capture
    }
}

/// [`CheckpointService::capture_baseline`]'s input.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CaptureBaselineInput {
    pub thread_id: String,
    pub cwd: String,
    /// The fold's checkpoint rows, when the caller has them. A `missing` placeholder carries a turn count but no ref, so the derived counter
    /// must see it; without this the counter falls back to the refs on disk alone.
    pub checkpoints: Option<Rc<Vec<Checkpoint>>>,
    /// The turn this baseline precedes. Recorded as the thread's started turn, which is what lets a stale `turn.aborted` for a DIFFERENT turn
    /// be refused at turn end rather than minting a checkpoint nobody expects. TS's `null` and absent mean the same here.
    pub turn_id: Option<String>,
    /// The baseline's own turn count: the ordinal of the turn about to start, minus one. Overrides the derived counter; the ref it names
    /// answers `ready` untouched when it already exists and is captured otherwise.
    pub turn_count: Option<i64>,
}

/// [`CheckpointService::capture_turn_end`]'s input.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CaptureTurnEndInput {
    pub thread_id: String,
    pub cwd: String,
    pub turn_id: Option<String>,
    pub assistant_message_id: Option<String>,
    /// As in [`CaptureBaselineInput::checkpoints`]: placeholders and already-captured turns live in the fold.
    pub checkpoints: Option<Rc<Vec<Checkpoint>>>,
    /// The session's active turn, when known: only it may produce a completion checkpoint. TS's `null` and absent mean the same here.
    pub active_turn_id: Option<String>,
    /// The turn the host recorded as started, when it tracks one itself; otherwise the service uses what `capture_baseline` told it.
    pub started_turn_id: Option<String>,
    /// The completing turn's ordinal (§5.5), preferred over every derivation.
    pub turn_count: Option<i64>,
}

/// [`CheckpointService::read_turn_diff`]'s input.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ReadTurnDiffInput {
    pub thread_id: String,
    pub cwd: String,
    pub from_turn_count: i64,
    pub to_turn_count: i64,
    /// Hide whitespace-only changes. `None` is `false`.
    pub ignore_whitespace: Option<bool>,
}

/// [`CheckpointService::prune_above`]'s input.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PruneAboveInput {
    pub thread_id: String,
    pub cwd: String,
    pub target_turn_count: i64,
    pub dropped_turn_counts: Option<Vec<i64>>,
}

/// [`CheckpointService::delete_thread_refs`]'s input.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DeleteThreadRefsInput {
    pub thread_id: String,
    pub cwd: String,
}

/// One hidden ref per turn: `refs/orquester/checkpoints/<base64url(threadId)>/turn/<n>`. Nothing touches the user's branch, HEAD or visible
/// reflog. **Non-git projects skip checkpoints silently**, and a capture or diff failure appends `checkpoint.capture.failed` and never fails
/// the turn (§5.4).
pub trait CheckpointService {
    /// On `turn.started`, and on the `/turn` dispatch, before the provider is asked, so the baseline really is the tree as it was before the
    /// turn: capture the baseline at `turn/<turn_count>` if absent.
    ///
    /// Checkpoints are numbered by turn ORDER (§5.5, `@orquester/api`'s `turns`): the turn with ordinal N has its baseline at `turn/<N - 1>`
    /// and its completion checkpoint at `turn/<N>`, so the numbers stay pinned to the turns they describe even where a non-git stretch, a
    /// failed capture or a resumed history left no checkpoint: sparse ref numbers are expected. The host names the count through
    /// `turn_count`; without it the count is derived as the highest checkpoint turn count the thread already has.
    ///
    /// **`None` means this project has no checkpoints at all** (it is not a git work tree). A baseline that was already published answers
    /// `status: "ready"` instead, because the two are not the same thing: from a thread's second turn onwards the baseline is always already
    /// there.
    fn capture_baseline(&self, input: CaptureBaselineInput) -> Promise<Result<Option<CaptureResult>>>;
    /// On `turn.completed` / `turn.aborted`: capture the turn's completion checkpoint and diff it against the baseline one below it. The count
    /// is the completing turn's ordinal when the host names it (`turn_count`), else the count of a placeholder left by `turn.diff.updated`,
    /// **reused at its own turn count** rather than incremented past, else the highest existing count plus one. Only the session's active turn
    /// may produce a completion checkpoint, and a turn that already has a non-placeholder checkpoint is skipped. A missing baseline keeps the
    /// post ref and records an empty file list.
    fn capture_turn_end(&self, input: CaptureTurnEndInput) -> Promise<Result<Option<TurnDiffSummary>>>;
    /// `GET …/turns/:n/diff`. `from == to` short-circuits to an empty diff without touching git; a turn above the thread's highest checkpoint
    /// is a 404 rather than an empty result. Cached in memory by `(thread_id, from, to, ignore_whitespace)`: derived state, dropped freely. A
    /// binary file is git's one-line "Binary files … differ", never a binary patch.
    fn read_turn_diff(&self, input: ReadTurnDiffInput) -> Promise<Result<String>>;
    /// §5.5 step 4: delete every checkpoint ref above the target turn count, and every ref whose count is in `dropped_turn_counts`, the
    /// checkpoint counts of the turns the rewind drops. A thread written before checkpoints were numbered by turn order carries DENSE counts
    /// (a resumed thread's 28th turn can own `turn/2`), which a bare `> target` test would leave behind.
    fn prune_above(&self, input: PruneAboveInput) -> Promise<Result<()>>;
    /// §6.1 cascade: delete every ref under the thread's prefix.
    fn delete_thread_refs(&self, input: DeleteThreadRefsInput) -> Promise<Result<()>>;
    /// §5.5 step 2, run **before anything on disk is touched**. Fails for an adapter with `supports_conversation_rollback: false` (Grok).
    fn assert_rollback_supported(&self, adapter: AgentAdapterId) -> Result<()>;
}

// Liveness (§3.1, §6.4)

/// `(thread_id, task_id)` → the owning adapter's answer to "is this background task's work still running?": `Some(true)` it runs (however
/// quiet), `Some(false)` it is gone (its process exited, its provider dropped it, its session ended), `None` the adapter cannot tell (the
/// registry then bounds the row by time). Synchronous and cheap: it is asked on every liveness read.
pub type TaskLivenessProbe = Rc<dyn Fn(&str, &str) -> Option<bool>>;

/// [`LiveBackgroundTask::kind`]: `Agent`, a subagent; `Background`, a background shell or watch loop.
pub use orq_agent_host_support_1::agent_host::host_protocol::AgentHostBackgroundTaskKind as LiveBackgroundTaskKind;

/// One live background task, for the drain's blocker list (`/health` `backgroundTasks`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LiveBackgroundTask {
    pub task_id: String,
    pub kind: LiveBackgroundTaskKind,
    /// When the registry first saw it live (ISO).
    pub since: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
}

/// T3's two-state background liveness, per thread and **in memory only**.
///
/// Fed from the same task events the roster folds, classifying each transition rather than making it sticky: a task reporting `idle` or any
/// terminal status drops out, a status-free progress row never resurrects one, and a subagent's own shells count as background work (they can
/// outlive the agent) while a *nested* agent counts as an agent.
///
/// Deliberately not persisted: after a host restart the registry is empty, which is correct, because orphaned background work is not live.
pub trait LivenessRegistry {
    /// Fold one task event (or a `session.exited`) into the registry.
    fn observe(&self, event: &RuntimeEvent);
    /// The thread's background liveness, per §3.1.
    fn liveness(&self, thread_id: &str) -> Option<BackgroundLiveness>;
    /// How many live *agent* rows the thread has, for the banner's copy (§7.6).
    fn live_agent_count(&self, thread_id: &str) -> i64;
    /// Every live task of the thread.
    fn live_tasks(&self, thread_id: &str) -> Vec<LiveBackgroundTask>;
    /// Install (or remove) the adapters' [`TaskLivenessProbe`].
    fn set_probe(&self, probe: Option<TaskLivenessProbe>);
    /// `session.exited` clears the thread.
    fn clear(&self, thread_id: &str);
}

// Provider snapshots (§3.2, §4.1, §6.3)

/// [`ProviderSnapshotRegistry::refresh`]'s input.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProviderRefreshInput {
    /// Refresh just this directory's overlay (§4.6.4).
    pub cwd: Option<String>,
}

/// Snapshots refresh on a slow interval, not per request (§3.2): computed on demand, cached, re-probed in the background every few minutes.
/// Refreshes are **serialised** so two clients opening Settings cannot run two probes, an identical configuration short-circuits to the cached
/// value, and a refresh only runs while something is actually watching provider status.
///
/// The last snapshot is persisted next to the registry so a restarted host can render agent cards before the first live probe returns, and it
/// is **keyed by the agent id it was written for** rather than trusted by filename.
pub trait ProviderSnapshotRegistry {
    /// Cached snapshots for every adapter. Never blocks on a probe.
    fn all(&self) -> Vec<Rc<ProviderSnapshot>>;
    fn get(&self, adapter_id: AgentAdapterId) -> Option<Rc<ProviderSnapshot>>;
    /// Explicit user refresh (`POST /api/agent/providers/:id/refresh`), the only refresh allowed to re-read model catalogs (§6.3).
    fn refresh(&self, adapter_id: AgentAdapterId, input: ProviderRefreshInput) -> Promise<Result<Rc<ProviderSnapshot>>>;
    /// Forked off session start and off the reused-session path so it never delays a turn (§4.6.4). Collapses concurrent requests for the same
    /// `(adapter, cwd)` into one and never re-probes a cwd already present.
    fn ensure_workspace_snapshot(&self, adapter_id: AgentAdapterId, cwd: &str);
    /// Merge a sparse `account.rate-limits.updated` onto the cached snapshot by window id.
    fn apply_usage_limits(&self, adapter_id: AgentAdapterId, event: &RuntimeEvent);
    /// Subscribe to changes; the host broadcasts `agent.providers.changed` from this. [`Subscription::off`] unsubscribes; dropping it does not.
    fn on_change(&self, listener: Rc<dyn Fn(AgentAdapterId)>) -> Subscription;
}
