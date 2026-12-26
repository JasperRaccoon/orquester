//! Port of apps/daemon/src/agent-chat/lineage.ts
//!
//! Thread lineage, the daemon side (spec 2026-10-14 §6): a thread's parent and children as the tab records name them, and the merge
//! back: a child's result sent to its parent as an ordinary `/turn`, queued while the parent is busy.
//!
//! The same queue is the DELIVERY QUEUE of the agent conversation protocol (unified MCP design 2026-10-15 §8.3): an entry is a
//! fork's `merge` (no `kind`, as every entry before the field), a `reply` the reply router (`replies.rs`) delivers to the chat that
//! asked for it, or a `message` sent with `reply: "wait" | "notify"`. Direct messages and their notifications may steer a running
//! turn. In every case `parent_session_id` receives the turn and `child_session_id` is the other chat; either may Deliver now or
//! Discard it. Each entry's turn carries its exchange (`caused_by`, §8.4). The router hears every post and discard of its entries
//! BEFORE the entry leaves the queue ([`DeliveryListener`]), so a crash in between never loses which turn a message became.
//!
//! Every send goes through `DaemonApi`, so the parent's turn is gated, receipted and broadcast exactly as the GUI's own. A queued
//! merge is persisted BEFORE the caller hears "queued" (`agent-merge-outbox.json`) with the `commandId` it will be delivered under,
//! so a daemon restart neither loses it nor (the host's receipts deduplicate a re-post) delivers it twice.
//!
//! Delivery waits on the bus, never on a sleep: every `sessions` event about a parent with a queued merge re-checks it, one merge
//! per idle point (the merge's own turn makes the parent busy again). A slow safety re-check runs only while something is queued,
//! for an event that never came. Every delivery to a parent runs in that parent's lane, oldest merge first.
//!
//! Nothing a caller was told is "queued" disappears silently: a parent that refuses it (after a few tries for the one refusal of
//! the moment, the host's post-gate deadline: `is_deadline_refusal`) or is closed leaves it `failed`, shown on both tabs
//! (`SessionSummary::pending_merges`) for the user to deliver anyway or discard.
use async_trait::async_trait;
use indexmap::{IndexMap, IndexSet};
use orq_api_5::api_pkg::{SessionLineageResponse, SessionSummary};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    MAX_TURN_INPUT_CHARS, MERGE_BACK_OVERHEAD_CHARS, MergeBackActionResponse, MergeBackResponse, PendingMergeBack, TARGET_BUSY, ThreadHeadResponse,
    ThreadSnapshotPayload,
};
use orq_config_3::config_pkg::{MergeOutbox, MergeOutboxEntry};
use orq_contracts_1::mcp::daemon_api_contract::DaemonApi;
use rt::console::Logger;
use rt::date::Date;
use rt::events::Subscription;
use rt::time::Timer;
use rt::{ErrorClass, Promise};
use serde_json::Value;
use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

rt::string_enum! {
    /// [`LineageError::code`].
    pub enum LineageErrorCode {
        ThreadNotFound = "THREAD_NOT_FOUND",
        InvalidCommand = "INVALID_COMMAND",
        CommandRejected = "COMMAND_REJECTED",
        HostUnavailable = "HOST_UNAVAILABLE",
        ExchangeLimit = "EXCHANGE_LIMIT",
        /// The wire's [`TARGET_BUSY`].
        TargetBusy = "TARGET_BUSY",
    }
}

/// A refusal the route maps onto the §6.2 envelope.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LineageError {
    pub message: String,
    pub code: LineageErrorCode,
}
impl LineageError {
    pub fn new(message: impl Into<String>, code: LineageErrorCode) -> Self {
        Self { message: message.into(), code }
    }
}
impl ErrorClass for LineageError {
    fn name(&self) -> Cow<'static, str> {
        "LineageError".into()
    }
    fn message(&self) -> String {
        self.message.clone()
    }
    fn code(&self) -> Option<String> {
        Some(self.code.as_str().into())
    }
}

/// The tab records the service reads: copies of them as they are now.
pub trait LineageSessions {
    fn get(&self, id: &str) -> Option<SessionSummary>;
    fn list(&self, project_path: Option<&str>) -> Vec<SessionSummary>;
}

/// The constructor argument of [`LineageService`].
#[derive(Clone)]
pub struct LineageServiceOptions {
    pub sessions: Rc<dyn LineageSessions>,
    pub outbox_file: String,
    /// Silent when `None`; only `warn` is used.
    pub logger: Option<Rc<dyn Logger>>,
    /// `new Date()` when `None`.
    pub now: Option<Rc<dyn Fn() -> Date>>,
    /// `randomUUID` when `None`.
    pub new_id: Option<Rc<dyn Fn() -> String>>,
    /// The safety re-check while something is queued (default 30 s); 0 disables it (tests).
    pub recheck_ms: Option<i64>,
    /// How long after a deadline refusal a merge is tried again (default: the safety re-check's).
    pub retry_delay_ms: Option<i64>,
    /// `(session_id, merges)`: publish a tab's pending merges (`SessionSummary::pending_merges`, never persisted).
    pub set_pending_merges: Option<Rc<dyn Fn(&str, Vec<PendingMergeBack>)>>,
    /// Whether the daemon's tab records loaded. Until they have, a tab missing from `sessions` may still exist, so no merge is
    /// dropped for it ([`LineageService::prune_orphans`]). Default: loaded.
    pub sessions_loaded: Option<Rc<dyn Fn() -> bool>>,
}
impl LineageServiceOptions {
    /// `{sessions, outboxFile}`: every optional field absent.
    pub fn new(sessions: Rc<dyn LineageSessions>, outbox_file: impl Into<String>) -> Self {
        Self {
            sessions,
            outbox_file: outbox_file.into(),
            logger: None,
            now: None,
            new_id: None,
            recheck_ms: None,
            retry_delay_ms: None,
            set_pending_merges: None,
            sessions_loaded: None,
        }
    }
}

/// What the reply router (`replies.rs`) hears from the delivery queue. `posted` and `discarded` are awaited in the receiving chat's
/// lane BEFORE the entry leaves the queue, so the router's own record is written first: an entry missing from the queue was either
/// posted (and the router knows its turn) or discarded (and the router knows that).
///
/// The methods take `&self`: an implementation that starts background work or subscribes keeps a `Weak` to itself.
#[async_trait(?Send)]
pub trait DeliveryListener {
    /// The daemon's API is bound (the queue's own [`LineageService::attach_api`]): the router starts.
    fn attach_api(&self, api: Rc<dyn DaemonApi>);
    /// `entry`'s turn was accepted under `command_id` at the receiver's `seq`. Not meant to fail: the queue only logs an error.
    async fn posted(&self, entry: &MergeOutboxEntry, command_id: &str, seq: i64) -> rt::Result<()>;
    /// `by_session_id` (the receiver or the other chat) discarded `entry`. Not meant to fail: the queue ignores an error.
    async fn discarded(&self, entry: &MergeOutboxEntry, by_session_id: &str) -> rt::Result<()>;
    /// The queue stops: so does the router.
    async fn stop(&self) -> rt::Result<()>;
    /// Asked in the receiver's lane right before the queue posts `entry` on its own (an immediate post or a drain; never the user's
    /// Deliver now). `None` posts as usual. Synchronous, so no stop can land between the answer and the post.
    fn post_veto(&self, _entry: &MergeOutboxEntry) -> Option<PostVeto> {
        None
    }
}

/// [`DeliveryListener::post_veto`]'s answer; TS's `null` (post as usual) is `None` around it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PostVeto {
    /// Keep it for the user, saying why.
    Hold { reason: String },
    /// Take it off the queue.
    Drop,
    /// Leave it queued for later ([`LineageService::kick`] brings it round).
    Defer,
}

/// [`LineageService::enqueue`]'s answer (TS's inline `{delivery: "sent", seq} | {delivery: "queued"}`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EnqueueOutcome {
    /// The receiver took it now, at this sequence.
    Sent { seq: i64 },
    /// It waits in the queue.
    Queued,
}

const DEFAULT_RECHECK_MS: i64 = 30_000;

/// What a merge's text may hold, header excluded: the parent's `/turn` cap minus the header (UTF-16 units).
pub const MERGE_BACK_MAX_TEXT_CHARS: usize = MAX_TURN_INPUT_CHARS - MERGE_BACK_OVERHEAD_CHARS;

/// Whether a chat takes a message now. Reads both the summary and the host head because the summary can lag. TS's default
/// (`allow_steer` false) requires an idle thread. A steer can also join a running turn, including a continuing goal.
pub fn accepts_message(summary: &SessionSummary, thread: &ThreadHeadResponse, allow_steer: bool) -> bool {
    todo!()
}

/// The child's final assistant reply: its latest settled turn's answer, as the timeline shows it; "" without one.
pub fn final_reply(snap: &ThreadSnapshotPayload) -> String {
    todo!()
}

/// A queued entry: one shared object, changed in place and compared by identity, as in TS.
type SharedEntry = Rc<RefCell<MergeOutboxEntry>>;

/// The lineage reads, the merge back and the delivery queue.
pub struct LineageService {
    opts: LineageServiceOptions,
    api: RefCell<Option<Rc<dyn DaemonApi>>>,
    /// The outbox's readable entries, oldest first.
    entries: RefCell<Vec<SharedEntry>>,
    /// The rest of the outbox (its `entries` stay empty here), written back as found.
    outbox_rest: RefCell<MergeOutbox>,
    /// Why the outbox may not be written this run (it could not be read), or `None`.
    read_only: RefCell<Option<String>>,
    unsubscribe: RefCell<Option<Subscription>>,
    recheck: RefCell<Option<Timer>>,
    /// One lane per parent: every delivery to a parent (a merge sent at once, a queued one drained, a "deliver now") runs in it, one
    /// after another, so the oldest eligible entry goes first. A merge waiting for idle cannot block a steer.
    lanes: RefCell<IndexMap<String, Promise<()>>>,
    /// Parents with a drain already waiting in their lane: one is enough.
    drain_waiting: RefCell<IndexSet<String>>,
    /// The tail of the ordered outbox writes.
    writes: RefCell<Promise<()>>,
    /// Outbox writes queued and not yet landed ([`Self::has_work_in_flight`]).
    pending_writes: Cell<usize>,
    stopped: Cell<bool>,
    /// Sessions whose pending merges were last published as non-empty.
    published: RefCell<IndexSet<String>>,
    /// The reply router, once wired; it starts and stops with this queue.
    listener: RefCell<Option<Rc<dyn DeliveryListener>>>,
    /// When a merge refused by a deadline may be tried again (epoch ms): never back to back.
    retry_at: RefCell<IndexMap<String, i64>>,
    /// Merges delivered lately and the parent's seq then, for an action that arrives after.
    delivered: RefCell<IndexMap<String, i64>>,
}

impl LineageService {
    /// An empty queue: call [`Self::load`], then [`Self::attach_api`].
    pub fn new(opts: LineageServiceOptions) -> Rc<Self> {
        Rc::new(Self {
            opts,
            api: RefCell::default(),
            entries: RefCell::default(),
            outbox_rest: RefCell::default(),
            read_only: RefCell::default(),
            unsubscribe: RefCell::default(),
            recheck: RefCell::default(),
            lanes: RefCell::default(),
            drain_waiting: RefCell::default(),
            writes: RefCell::new(Promise::resolved(())),
            pending_writes: Cell::new(0),
            stopped: Cell::new(false),
            published: RefCell::default(),
            listener: RefCell::default(),
            retry_at: RefCell::default(),
            delivered: RefCell::default(),
        })
    }

    /// Wire the reply router; it is given the daemon's API now when that is already bound.
    pub fn set_delivery_listener(&self, listener: Rc<dyn DeliveryListener>) {
        self.listener.replace(Some(listener.clone()));
        let api = self.api.borrow().clone();
        if let Some(api) = api {
            listener.attach_api(api);
        }
    }

    /// Read the outbox. Missing: empty. Unreadable (permissions, I/O): empty and READ-ONLY for this run: the file may hold queued
    /// merges, so it is never written over and nothing new is queued (`merge_back` refuses rather than answer "queued"). Not a
    /// version-1 outbox (bad JSON, another version): moved aside to `agent-merge-outbox.json.corrupt-<stamp>` and empty; if it
    /// cannot be moved, read-only. Unknown entries and top-level keys are kept by every rewrite.
    pub async fn load(&self) {
        todo!()
    }

    /// Bind the daemon's own API (built after the services, on the unix app) and deliver what is due. Until then a merge answers
    /// 503 HOST_UNAVAILABLE.
    pub fn attach_api(self: &Rc<Self>, api: Rc<dyn DaemonApi>) {
        todo!()
    }

    /// Merges whose parent AND fork tabs are both closed: nobody can deliver or discard them any more, so they leave the outbox
    /// instead of staying in it forever (D-T2). Only once the tab records are known to have loaded. Runs from now, awaited or not.
    pub fn prune_orphans(self: &Rc<Self>) -> Promise<()> {
        todo!()
    }

    /// Stop delivering, and the router with it; resolves once the queued outbox writes have landed. Fails as the router's stop does.
    pub async fn stop(&self) -> rt::Result<()> {
        todo!()
    }

    /// Every merge the parents have not taken, for tests and the lineage read.
    pub fn pending(&self) -> Vec<PendingMergeBack> {
        todo!()
    }

    /// The merges a session sent that are still pending, and those addressed to it.
    pub fn pending_for(&self, session_id: &str) -> Vec<PendingMergeBack> {
        todo!()
    }

    /// `GET …/lineage`: the session's parent, children (oldest first) and the merges waiting on or for it. Fails with a
    /// [`LineageError`].
    pub fn view(&self, session_id: &str) -> rt::Result<SessionLineageResponse> {
        todo!()
    }

    /// `POST …/merge-back` on the CHILD: send its result (`text`, else its final reply) to the parent, now when the parent is idle
    /// and nothing older waits for it, else once it is. Runs in the parent's lane, so it is ordered with every other delivery to
    /// that parent. `request`: the raw body, a `MergeBackRequest` checked here (`Null` reads as `{}`). Refusals are
    /// [`LineageError`]s.
    pub async fn merge_back(self: &Rc<Self>, child_id: &str, request: &Value) -> rt::Result<MergeBackResponse> {
        todo!()
    }

    /// `POST …/merge-back/:mergeId` from the fork that sent a pending merge or the parent it is addressed to: `deliver` sends it now,
    /// whatever the parent is doing: an ordinary `/turn`, so a running turn is steered, as any message sent then would be (the one
    /// way past a parent whose goal keeps it busy); a failed merge is tried afresh. `discard` drops it. `request`: the raw body, a
    /// `MergeBackActionRequest` checked here. Refusals are [`LineageError`]s.
    pub async fn act_on_merge(self: &Rc<Self>, session_id: &str, merge_id: &str, request: &Value) -> rt::Result<MergeBackActionResponse> {
        todo!()
    }

    /// Resolves once nothing is in flight: every parent's delivery lane has drained and the queued outbox writes have landed. It
    /// loops while work keeps arriving, so work those steps start meanwhile is waited for too. It waits for in-flight work only,
    /// never for timers: a retry delay and the safety re-check's next tick are not work in flight. What the reply router does with a
    /// post it is told of is the router's (its own `when_idle`; wait for both while either has work).
    pub async fn when_idle(&self) {
        todo!()
    }

    /// True while a step is in flight (see [`Self::when_idle`]).
    pub fn has_work_in_flight(&self) -> bool {
        !self.lanes.borrow().is_empty() || self.pending_writes.get() > 0
    }

    /// The reply router's way in (§8.3): queue `entry` (a `message` for a target or a `reply` for a requester), persisted before
    /// posting. Send the oldest eligible entry now and keep the rest queued until the receiver can take them. A first refusal of a
    /// `message` that waiting will not cure takes it back out and fails with a [`LineageError`] (the sender hears it now, nothing
    /// was queued); one of a `reply` leaves it `failed` for the user. A repeat of a queued entry's id answers `Queued`.
    pub async fn enqueue(self: &Rc<Self>, entry: MergeOutboxEntry) -> rt::Result<EnqueueOutcome> {
        todo!()
    }

    /// Whether an entry with this id waits in the queue.
    pub fn has(&self, merge_id: &str) -> bool {
        self.entries.borrow().iter().any(|entry| entry.borrow().merge_id == merge_id)
    }

    /// Take a queued entry back if no post of it has started (the router hands a waiter a reply it had queued for the requester,
    /// §8.3): true when it was still queued and is now gone. Runs in the receiver's lane, so it never races a drain posting it.
    pub async fn retract(self: &Rc<Self>, merge_id: &str) -> bool {
        todo!()
    }

    /// Look at `parent_id`'s queue again now, in the background (a deferral ended).
    pub fn kick(self: &Rc<Self>, parent_id: &str) {
        todo!()
    }

    /// The router holds a queued entry for the user (a reply waiting for a chat that was stopped): it stays in the queue, shown on
    /// both tabs with its reason, and is posted only by Deliver now, never at the receiver's next idle point. Runs in the
    /// receiver's lane, so never mid-post.
    pub async fn hold(self: &Rc<Self>, merge_id: &str, reason: &str) {
        todo!()
    }

    /// TS `drop` (a name Rust reserves on an `Rc`): the router drops an entry nobody can take any more (its receiver or its sender
    /// closed). No listener call.
    pub async fn drop_entry(self: &Rc<Self>, merge_id: &str) {
        todo!()
    }
}

/// How one post of an entry ended.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Delivery {
    Sent { seq: i64, command_id: String },
    /// A delivery precondition was refused. Retry without counting an attempt.
    Busy,
    Unavailable,
    Refused { message: String, retryable: bool },
}

/// How many times a merge the host refused for a deadline (`is_deadline_refusal`) is tried, a retry delay apart, before it is marked
/// failed for the user to deliver or discard.
pub const MAX_DRAIN_ATTEMPTS: i64 = 3;

/// How many delivered merges are remembered for a late deliver/discard on them.
const DELIVERED_MEMORY: usize = 256;

/// The longest merge id a caller may choose (UTF-16 units): room is left for an attempt suffix.
pub const MAX_MERGE_ID_CHARS: usize = 180;

/// The `/turn` command id of a merge's current attempt. The host keeps a receipt per command id and REPLAYS a recorded rejection for
/// the same id, so a retry after a refusal must be a new command: the first attempt is the merge's own id and each refused attempt
/// moves it on (`<mergeId>:<n>`). A re-post after a 503 (nothing was recorded) keeps the id it had, and so does a re-post after a
/// crash between the send and the queue's write: the host's receipt answers it.
pub fn attempt_command_id(entry: &MergeOutboxEntry) -> String {
    if entry.attempts == 0 { entry.merge_id.clone() } else { format!("{}:{}", entry.merge_id, entry.attempts) }
}
