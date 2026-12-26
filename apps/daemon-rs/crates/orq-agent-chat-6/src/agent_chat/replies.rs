//! Port of apps/daemon/src/agent-chat/replies.ts
//!
//! Reply subscriptions: the agent conversation protocol's reply half (unified MCP design 2026-10-15 §8.3, §8.4, §13 d–e).
//!
//! `send_message` / `create_session` with `reply: "wait" | "notify"` reach [`ReplyRouter::subscribe`] through the socket-only route
//! `agent_chat_routes::reply_subscriptions(target)`. The subscription is written to `agent-reply-outbox.json` BEFORE the message goes
//! anywhere; the message then enters the target's delivery queue (`lineage.rs`, entry kind `message`). Before the entry leaves the queue, the
//! router reads its command receipt's events and binds the subscription to the opening user message of a new turn or the id of the running
//! turn it steered. A steer also records its position in the conversation so only assistant text after that message can go back.
//!
//! Exactly one consumer takes a settled reply (compare-and-set, every transition persisted before its effect; each CAS is one synchronous
//! step):
//! - the router, on the bound turn settling: `waiting → claimed-by-waiter` when a waiter is attached (it is handed the result), else
//!   `waiting | notify → claimed-by-router` and the result becomes a delivery to the requester (the queue again, kind `reply`, a fixed
//!   command id);
//! - the waiter, on its timeout or the bound turn needing the target's user: `waiting → notify`; if the router won, the waiter returns what
//!   it is handed.
//!
//! A wait that returns on needs-input leaves the subscription `notify`: the reply still comes.
//!
//! Restart (§13 e): `waiting` (no waiter survives) and `claimed-by-waiter` (its answer died with the process) load as `notify`; once the
//! daemon's API is bound and BEFORE a new subscription is accepted, every open subscription is re-read: a bound turn that settled while the
//! daemon was down is claimed and delivered once; a `claimed-by-router` one is not claimed again, its persisted delivery is resumed
//! (deliveries post under fixed command ids, so the host's receipts dedupe a re-post). A message never saved to the queue (the request died
//! first) is dropped.
//!
//! Closures: a target closed before replying delivers "closed before replying"; one closed after a waiter took its reply still has that reply
//! re-delivered (kept in memory when it was handed out) should the call go away; a requester closed first drops its subscriptions and pending
//! deliveries (logged). Notices: an empty final reply (§13 d), a failed or interrupted bound turn, a message discarded from the target's
//! queue. A delivery past `MAX_EXCHANGE_HOPS` (`hop + 1` of the replying turn) is delivered with the exchange-limit notice and outcome
//! `exchange-limit`; its turn's hop is past the cap, so no tool call from it can cause another turn.
//!
//! A Stop sticks (`delegates_stopped`): when a chat is stopped (interrupted, its agent stopped, or its tab closed), the delegate stop cascade
//! tells the router BEFORE it interrupts the delegated chats below it, and the router marks everything along those delegate links in one
//! synchronous step. A message still queued for a child is taken back (never run). An open subscription is marked `stopHold`: when its turn
//! settles, an interrupted or failed one ends `stopped` with nothing delivered (so the "interrupted before it replied" notice never wakes the
//! chat the user just stopped) and a completed one's reply is held for the user (Deliver now / Discard), never lost. Deliveries already
//! waiting are not posted either: a notice is dropped, a reply held. The queue asks the router right before every post of its own
//! (`post_veto`, in the receiver's lane), so a hand-off in flight when the stop lands is held or dropped too, and while a stop is on its way
//! to the host (`stop_requested`) replies to that chat wait. A child the user stops directly, its parent left running, still reports back as
//! before.
//!
//! Additive fields ride the records as passthrough keys: on a subscription `answeredNotice`, `released`, `handOuts`, `lostHandOuts`,
//! `unreadable`, `stopHold` and `rereads` (and `at`, `inputHash` inside its `posted`); on a delivery `held` (posted only by the user's
//! Deliver now), `stopped` (dropped because the chat it was for was stopped) and `notice`.
use async_trait::async_trait;
use indexmap::{IndexMap, IndexSet};
use orq_agent_chat_1::agent_chat::delegates::{DelegateStopLink, DelegateStopListener};
use orq_agent_chat_1::agent_chat::lineage::{DeliveryListener, EnqueueOutcome, LineageErrorCode, LineageService, LineageSessions, PostVeto};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    CallerPrincipal, CausedBy, MAX_TURN_INPUT_CHARS, ReplySubscriptionReleaseResponse, ReplySubscriptionResponse, ReplyWaitResponse,
    ReplyWaitTurnState, THREAD_MESSAGE_OVERHEAD_CHARS, ThreadSnapshotPayload, Turn,
};
use orq_config_3::config_pkg::{MergeOutboxEntry, ReplyAttentionNoticeRecord, ReplyDeliveryRecord, ReplyOutbox, ReplySubscriptionRecord};
use orq_contracts_1::mcp::daemon_api_contract::DaemonApi;
use rt::abort::AbortSignal;
use rt::console::Logger;
use rt::date::Date;
use rt::events::Subscription;
use rt::promise::Promise;
use rt::time::Timer;
use rt::{ErrorClass, path};
use serde_json::Value;
use std::any::Any;
use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

// Errors

rt::string_enum! {
    /// [`ReplyError::code`].
    pub enum ReplyErrorCode {
        ThreadNotFound = "THREAD_NOT_FOUND",
        InvalidCommand = "INVALID_COMMAND",
        CommandRejected = "COMMAND_REJECTED",
        HostUnavailable = "HOST_UNAVAILABLE",
        ExchangeLimit = "EXCHANGE_LIMIT",
        /// The wire's `REPLY_SUBSCRIPTION_LIMIT`.
        ReplySubscriptionLimit = "REPLY_SUBSCRIPTION_LIMIT",
        PermissionDenied = "PERMISSION_DENIED",
        /// The wire's `WAIT_CYCLE`.
        WaitCycle = "WAIT_CYCLE",
        /// The wire's `TARGET_BUSY`.
        TargetBusy = "TARGET_BUSY",
    }
}
impl ReplyErrorCode {
    /// Its [`REPLY_ERROR_STATUS`].
    pub const fn status(self) -> i64 {
        match self {
            Self::ThreadNotFound => 404,
            Self::InvalidCommand => 400,
            Self::HostUnavailable => 503,
            Self::ReplySubscriptionLimit => 429,
            Self::PermissionDenied => 403,
            Self::CommandRejected | Self::ExchangeLimit | Self::WaitCycle | Self::TargetBusy => 409,
        }
    }
}
impl From<LineageErrorCode> for ReplyErrorCode {
    /// The delivery queue's refusal, passed on under the same code.
    fn from(code: LineageErrorCode) -> Self {
        match code {
            LineageErrorCode::ThreadNotFound => Self::ThreadNotFound,
            LineageErrorCode::InvalidCommand => Self::InvalidCommand,
            LineageErrorCode::CommandRejected => Self::CommandRejected,
            LineageErrorCode::HostUnavailable => Self::HostUnavailable,
            LineageErrorCode::ExchangeLimit => Self::ExchangeLimit,
            LineageErrorCode::TargetBusy => Self::TargetBusy,
        }
    }
}

/// HTTP status per refusal (the routes answer `{error: {code, message}}`): TS's `REPLY_ERROR_STATUS[code]`.
pub const REPLY_ERROR_STATUS: fn(ReplyErrorCode) -> i64 = ReplyErrorCode::status;

/// A refusal of the router.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReplyError {
    pub message: String,
    pub code: ReplyErrorCode,
}
impl ReplyError {
    pub fn new(message: impl Into<String>, code: ReplyErrorCode) -> Self {
        Self { message: message.into(), code }
    }
}
impl ErrorClass for ReplyError {
    fn name(&self) -> Cow<'static, str> {
        "ReplyError".into()
    }
    fn message(&self) -> String {
        self.message.clone()
    }
    fn code(&self) -> Option<String> {
        Some(self.code.as_str().into())
    }
}

// Shapes

/// The delivery queue as the router uses it, as `Rc<dyn DeliveryQueue>`. An `Rc<LineageService>` is one as it is.
#[async_trait(?Send)]
pub trait DeliveryQueue {
    /// Post `entry` now or queue it.
    async fn enqueue(self: Rc<Self>, entry: MergeOutboxEntry) -> rt::Result<EnqueueOutcome>;
    fn has(&self, merge_id: &str) -> bool;
    /// TS's `drop`: take the entry off the queue, whatever its state.
    async fn drop_entry(self: Rc<Self>, merge_id: &str);
    /// Take a queued entry back if no post of it started; true when it is gone now.
    async fn retract(self: Rc<Self>, merge_id: &str) -> bool;
    /// Keep a queued entry for the user (Deliver now / Discard), never posted on its own, saying why.
    async fn hold(self: Rc<Self>, merge_id: &str, reason: &str);
    /// Look at a receiver's queue again now (a deferral ended).
    fn kick(self: Rc<Self>, receiver_id: &str);
}
#[async_trait(?Send)]
impl DeliveryQueue for LineageService {
    async fn enqueue(self: Rc<Self>, entry: MergeOutboxEntry) -> rt::Result<EnqueueOutcome> {
        LineageService::enqueue(&self, entry).await
    }
    fn has(&self, merge_id: &str) -> bool {
        LineageService::has(self, merge_id)
    }
    async fn drop_entry(self: Rc<Self>, merge_id: &str) {
        LineageService::drop_entry(&self, merge_id).await
    }
    async fn retract(self: Rc<Self>, merge_id: &str) -> bool {
        LineageService::retract(&self, merge_id).await
    }
    async fn hold(self: Rc<Self>, merge_id: &str, reason: &str) {
        LineageService::hold(&self, merge_id, reason).await
    }
    fn kick(self: Rc<Self>, receiver_id: &str) {
        LineageService::kick(&self, receiver_id)
    }
}

/// A waiter's timer handle, whatever [`ReplyRouterOptions::set_timer`] returned (TS's `unknown`).
pub type ReplyTimer = Rc<dyn Any>;

/// The constructor argument of [`ReplyRouter`].
#[derive(Clone)]
pub struct ReplyRouterOptions {
    pub outbox_file: String,
    pub sessions: Rc<dyn LineageSessions>,
    pub queue: Rc<dyn DeliveryQueue>,
    /// Silent when `None`; only `warn` is used.
    pub logger: Option<Rc<dyn Logger>>,
    /// `new Date()` when `None`.
    pub now: Option<Rc<dyn Fn() -> Date>>,
    /// `randomUUID` when `None`.
    pub new_id: Option<Rc<dyn Fn() -> String>>,
    /// The safety re-check while anything is open (default 30 s); 0 disables it (tests).
    pub recheck_ms: Option<i64>,
    /// Whether the tab records loaded: until then a missing tab is not taken for a closed one. Default: loaded.
    pub sessions_loaded: Option<Rc<dyn Fn() -> bool>>,
    /// `(fn, ms)`: a waiter's timer (tests pass a fake clock's). `rt::time::set_timeout` when `None`.
    pub set_timer: Option<Rc<dyn Fn(Box<dyn FnOnce()>, i64) -> ReplyTimer>>,
    /// Clears a handle of [`Self::set_timer`].
    pub clear_timer: Option<Rc<dyn Fn(ReplyTimer)>>,
}
impl ReplyRouterOptions {
    /// `{outboxFile, sessions, queue}`: every optional field absent.
    pub fn new(outbox_file: impl Into<String>, sessions: Rc<dyn LineageSessions>, queue: Rc<dyn DeliveryQueue>) -> Self {
        Self {
            outbox_file: outbox_file.into(),
            sessions,
            queue,
            logger: None,
            now: None,
            new_id: None,
            recheck_ms: None,
            sessions_loaded: None,
            set_timer: None,
            clear_timer: None,
        }
    }
}

/// The options of [`ReplyRouter::wait`] (TS's inline `{principal?, signal?}`).
#[derive(Clone, Default)]
pub struct ReplyWaitOptions {
    pub principal: Option<CallerPrincipal>,
    /// The request going away: ends the wait as its timeout would.
    pub signal: Option<AbortSignal>,
}

/// A delegate link a stop runs down: the stopped (or cascaded) chat and a chat it delegated to. The cascade's own type
/// (`delegates.rs`), which TS spells twice.
pub type StoppedDelegateLink = DelegateStopLink;

/// What a held reply says in the delivery queue (the lineage bar shows it with Deliver now / Discard).
pub const HELD_AFTER_STOP_TEXT: &str = "Held because this chat was stopped: Deliver now to hand it over, or Discard it.";

/// What a bound turn (or its absence) produced.
#[derive(Clone, Debug, PartialEq)]
pub enum ReplyResult {
    Turn {
        turn_id: Option<String>,
        state: ReplyWaitTurnState,
        /// The final assistant text, trimmed ("" for none).
        reply: String,
        error: Option<String>,
        /// The replying turn's own exchange, when the host recorded it.
        caused_by: Option<CausedBy>,
    },
    /// The target is closed.
    Closed {
        /// It had replied (a waiter took the reply), but the reply can no longer be read for a re-delivery: said truthfully, never
        /// "closed before replying".
        after_reply: bool,
    },
    /// No reply will come, said in `text` (a whole sentence for the requester): the message was discarded from the target's queue, its turn
    /// was rewound or could not be identified, or the subscription outlived [`MAX_SUBSCRIPTION_AGE_MS`].
    Notice { text: String },
}

/// Reads of a released reply before it is given up as unreadable (the first, then the safety re-checks).
pub const MAX_REDELIVERY_READS: i64 = 5;
/// After an inconclusive history lookup, the next one waits this long, doubling up to the max.
pub const HISTORY_RETRY_MIN_MS: i64 = 60_000;
pub const HISTORY_RETRY_MAX_MS: i64 = 60 * 60 * 1000;
/// A subscription open this long ends with a notice and frees its slot (no reply came).
pub const MAX_SUBSCRIPTION_AGE_MS: i64 = 7 * 24 * 60 * 60 * 1000;
/// A posted message whose turn could not be identified (no readable receipt events, no fallback match) for this long ends with a notice.
pub const UNBOUND_GRACE_MS: i64 = 60 * 60 * 1000;
/// Room the exchange-limit line and the cut marker need below the turn cap.
const DELIVERY_SLACK_CHARS: usize = 512;
/// The longest reply a delivery carries whole (UTF-16 units).
pub const REPLY_DELIVERY_MAX_TEXT_CHARS: usize = MAX_TURN_INPUT_CHARS - THREAD_MESSAGE_OVERHEAD_CHARS - DELIVERY_SLACK_CHARS;

// The router

/// An outbox record: one shared object, changed in place and compared by identity, as in TS.
type Shared<T> = Rc<RefCell<T>>;

/// One attached wait. `live` is the liveness token: false once its caller is gone (released, timed out, aborted); the router hands a result
/// only to a live waiter, else delivers it.
struct Waiter {
    live: Cell<bool>,
    resolve: Box<dyn Fn(ReplyResult)>,
    needs_input: Box<dyn Fn()>,
    /// The caller is gone: settle the wait as `notify` (the reply comes as a message).
    release: Box<dyn Fn()>,
}

/// When an inconclusive history lookup may run again, and its current delay.
struct HistoryBackoff {
    next_at: i64,
    delay_ms: i64,
}

/// The reply router. What the delivery queue and the stop cascade call is its [`DeliveryListener`] (`attach_api`, `posted`, `discarded`,
/// `stop`, `post_veto`) and [`DelegateStopListener`] (`delegates_stopped`, `stop_requested`, `stop_resolved`).
pub struct ReplyRouter {
    /// Itself, for the listener methods, which take `&self`.
    me: Weak<Self>,
    opts: ReplyRouterOptions,
    api: RefCell<Option<Rc<dyn DaemonApi>>>,
    subs: RefCell<Vec<Shared<ReplySubscriptionRecord>>>,
    outbox_deliveries: RefCell<Vec<Shared<ReplyDeliveryRecord>>>,
    notices: RefCell<Vec<Shared<ReplyAttentionNoticeRecord>>>,
    /// The rest of the outbox (its three lists stay empty here), written back as found.
    outbox_rest: RefCell<ReplyOutbox>,
    /// Why the outbox may not be written this run, or `None`.
    read_only: RefCell<Option<String>>,
    /// The tail of the ordered outbox writes.
    writes: RefCell<Promise<()>>,
    /// Outbox writes queued and not yet landed ([`Self::has_work_in_flight`]).
    pending_writes: Cell<usize>,
    unsubscribe: RefCell<Option<Subscription>>,
    recheck: RefCell<Option<Timer>>,
    stopped: Cell<bool>,
    /// Resolved once the boot reconciliation ran; new subscriptions wait for it (§13 e).
    ready: RefCell<Option<Promise<()>>>,
    waiters: RefCell<IndexMap<String, Rc<Waiter>>>,
    /// Per target: the evaluation chain, and whether one more pass is already queued on it.
    eval_tail: RefCell<IndexMap<String, Promise<()>>>,
    eval_queued: RefCell<IndexSet<String>>,
    /// Deliveries being handed to the queue right now: never twice at once.
    handing: RefCell<IndexSet<String>>,
    /// Released replies being re-delivered right now.
    redelivering: RefCell<IndexSet<String>>,
    /// `claimed-by-router` subscriptions being resumed right now.
    resuming: RefCell<IndexSet<String>>,
    /// Per subscription.
    history_backoff: RefCell<IndexMap<String, HistoryBackoff>>,
    /// Per target, the summary fields last evaluated on: an event that changes none of them reads nothing.
    seen: RefCell<IndexMap<String, String>>,
    /// The reply each recent waiter was handed, by subscription: a closed target's thread can no longer be read, so a re-delivery after it
    /// closed takes the reply from here (this process only).
    handed_out: RefCell<IndexMap<String, ReplyResult>>,
    /// Steps started without a caller awaiting them (deliveries, a wait attaching), by a running number: [`Self::when_idle`] waits for them.
    in_flight: RefCell<IndexMap<u64, Promise<()>>>,
    next_in_flight: Cell<u64>,
    /// Chats whose stop is on its way to the host, by count.
    stopping: RefCell<IndexMap<String, i64>>,
    /// Per delegated child: the attention scan chain, and whether one more pass is already queued on it.
    attention_tail: RefCell<IndexMap<String, Promise<()>>>,
    attention_queued: RefCell<IndexSet<String>>,
}

impl ReplyRouter {
    /// An empty router: call [`Self::load`], then make it the queue's listener, whose `attach_api` starts it.
    pub fn new(opts: ReplyRouterOptions) -> Rc<Self> {
        Rc::new_cyclic(|me| Self {
            me: me.clone(),
            opts,
            api: RefCell::default(),
            subs: RefCell::default(),
            outbox_deliveries: RefCell::default(),
            notices: RefCell::default(),
            outbox_rest: RefCell::default(),
            read_only: RefCell::default(),
            writes: RefCell::new(Promise::resolved(())),
            pending_writes: Cell::default(),
            unsubscribe: RefCell::default(),
            recheck: RefCell::default(),
            stopped: Cell::default(),
            ready: RefCell::default(),
            waiters: RefCell::default(),
            eval_tail: RefCell::default(),
            eval_queued: RefCell::default(),
            handing: RefCell::default(),
            redelivering: RefCell::default(),
            resuming: RefCell::default(),
            history_backoff: RefCell::default(),
            seen: RefCell::default(),
            handed_out: RefCell::default(),
            in_flight: RefCell::default(),
            next_in_flight: Cell::default(),
            stopping: RefCell::default(),
            attention_tail: RefCell::default(),
            attention_queued: RefCell::default(),
        })
    }

    /// Read the outbox (missing: empty; unreadable: empty and read-only for this run; not a version-1 outbox: moved aside, empty), then turn
    /// every `waiting` and `claimed-by-waiter` subscription into `notify`: no waiter survives a restart (§8.3). Never fails.
    pub async fn load(self: &Rc<Self>) {
        todo!()
    }

    /// Resolves once the boot reconciliation finished (tests, and every new subscription); at once before `attach_api`.
    pub fn when_ready(&self) -> Promise<()> {
        self.ready.borrow().clone().unwrap_or_else(|| Promise::resolved(()))
    }

    /// Every readable subscription, as it is now (tests, views).
    pub fn subscriptions(&self) -> Vec<ReplySubscriptionRecord> {
        self.subs.borrow().iter().map(|sub| sub.borrow().clone()).collect()
    }

    /// Every readable delivery, as it is now (tests, views).
    pub fn deliveries(&self) -> Vec<ReplyDeliveryRecord> {
        self.outbox_deliveries.borrow().iter().map(|delivery| delivery.borrow().clone()).collect()
    }

    /// `POST agent_chat_routes::reply_subscriptions(target_id)` (socket-only; every field socket-trusted; an agent principal must be
    /// `fromThreadId`); `raw` is the request body. Persists the subscription, then hands the message to the delivery queue under the
    /// subscription's `command_id`. Runs from the call on, awaited or not; a refusal is a [`ReplyError`].
    pub fn subscribe(self: &Rc<Self>, target_id: &str, raw: &Value, principal: Option<CallerPrincipal>) -> Promise<rt::Result<ReplySubscriptionResponse>> {
        todo!()
    }

    /// `POST agent_chat_routes::reply_subscription_wait(target_id, subscription_id)`: attach the requester's waiter until the bound turn's
    /// reply, the timeout (`raw.timeoutSeconds`), or the bound turn needing the target's user. `opts.signal` ends it like the timeout. Runs
    /// from the call on, awaited or not; a refusal is a [`ReplyError`].
    pub fn wait(self: &Rc<Self>, target_id: &str, subscription_id: &str, raw: &Value, opts: ReplyWaitOptions) -> Promise<rt::Result<ReplyWaitResponse>> {
        todo!()
    }

    /// `POST …/reply-subscriptions/:subscriptionId/release` (socket-only): the requester's waiting call went away: cancelled
    /// (`DaemonApi::request` cannot abort its inject, so the caller says so) or its result never reached the provider. Deterministic in every
    /// order, by a persisted tombstone (`released`):
    /// - a waiter attached: marked dead at once (the router never hands it a result) and `waiting → notify` (CAS, persisted): the reply comes
    ///   as a message;
    /// - none attached yet: `waiting → notify` all the same, and a wait that attaches later answers `notify` at once: it can never become
    ///   `claimed-by-waiter`;
    /// - a waiter already took the reply (`done`, ended `waiter`, or taken back from the queue): the reply is re-delivered as a message, once
    ///   (one delivery record per subscription).
    ///
    /// Runs from the call on, awaited or not; a refusal is a [`ReplyError`].
    pub fn release(
        self: &Rc<Self>,
        target_id: &str,
        subscription_id: &str,
        principal: Option<CallerPrincipal>,
    ) -> Promise<rt::Result<ReplySubscriptionReleaseResponse>> {
        todo!()
    }

    /// Resolves once nothing is in flight: every target's evaluation has finished, every step started without an awaiting caller (a delivery,
    /// a requester's closure, a wait still attaching) is done, and the queued outbox writes have landed. It loops while work keeps arriving.
    /// It waits for in-flight work only, never for timers: an attached waiter, its timeout and the safety re-check's next tick are not work
    /// in flight. What the delivery queue does with a handed delivery afterwards is the queue's (`LineageService::when_idle`).
    pub async fn when_idle(&self) {
        todo!()
    }

    /// True while a step is in flight (see [`Self::when_idle`]).
    pub fn has_work_in_flight(&self) -> bool {
        !self.eval_tail.borrow().is_empty()
            || !self.attention_tail.borrow().is_empty()
            || !self.in_flight.borrow().is_empty()
            || self.pending_writes.get() > 0
    }

    /// The safety re-check's pass (run by its timer; tests call it directly instead of waiting).
    pub async fn recheck_now(self: &Rc<Self>) {
        todo!()
    }
}

#[async_trait(?Send)]
impl DeliveryListener for ReplyRouter {
    /// Bound by the delivery queue's own `attach_api`: listen on the bus, then reconcile (§13 e).
    fn attach_api(&self, api: Rc<dyn DaemonApi>) {
        todo!()
    }

    /// A queued entry's turn landed: bind a message's subscription, or mark a reply delivered.
    async fn posted(&self, entry: &MergeOutboxEntry, command_id: &str, seq: i64) -> rt::Result<()> {
        todo!()
    }

    /// A pending entry was discarded (Deliver now / Discard): a reply dropped, or a message that never ran.
    async fn discarded(&self, entry: &MergeOutboxEntry, by_session_id: &str) -> rt::Result<()> {
        todo!()
    }

    async fn stop(&self) -> rt::Result<()> {
        todo!()
    }

    /// Right before the queue posts a `reply` entry on its own, the record decides: held after a stop (kept for the user), dropped after a
    /// stop (taken off the queue), or deferred while a stop of its receiver is on its way to the host.
    fn post_veto(&self, entry: &MergeOutboxEntry) -> Option<PostVeto> {
        todo!()
    }
}

#[async_trait(?Send)]
impl DelegateStopListener for ReplyRouter {
    /// A chat was stopped (interrupted, its agent stopped, or its tab closed) and the delegate stop cascade is about to interrupt the chats it
    /// delegated to (`links`: every delegate link of the stopped tree, the root's own and those below). Called BEFORE those interrupts are
    /// posted. Every record is marked in ONE synchronous step (before this method's first await), and the queue asks `post_veto` right before
    /// each post of its own, so nothing in flight slips through:
    /// - an open subscription along a link: a message of it still queued for the child is taken back (ended `stopped`); a posted one is marked
    ///   `stopHold`: its turn's reply, if the turn completes, is held for the user, an interrupted or failed turn ends it `stopped` with
    ///   nothing delivered; a live waiter returns at once;
    /// - a delivery already waiting for the stopped chat is not posted: a notice (an interrupted, failed or closed turn) is dropped, a real
    ///   reply is held for the user (Deliver now / Discard);
    /// - an attention notice waiting for it is dropped.
    ///
    /// The children's own transcripts keep everything (`read_transcript`).
    async fn delegates_stopped(&self, links: &[StoppedDelegateLink]) -> rt::Result<()> {
        todo!()
    }

    /// A stop of `session_id` is on its way to the host (the command route, before it forwards): until `stop_resolved`, no reply is posted to
    /// it on the queue's own, so a turn the stop settles cannot be woken in the moment before the stop's own marks land.
    fn stop_requested(&self, session_id: &str) {
        todo!()
    }

    /// The host answered that stop (its marks, when it took it, already made): replies may flow again.
    fn stop_resolved(&self, session_id: &str) {
        todo!()
    }
}

// Pure helpers

/// `workspace/project` of a project path, as a header names it.
pub fn project_label(project_path: &str) -> String {
    let project = path::basename(project_path);
    let workspace = path::basename(&path::dirname(project_path));
    if workspace.is_empty() || workspace == project { project.to_string() } else { format!("{workspace}/{project}") }
}

/// A settled bound turn's result. With `steer_message_id`, only the assistant text after that message is the reply.
pub fn result_of(snap: &ThreadSnapshotPayload, turn: &Turn, steer_message_id: Option<&str>) -> ReplyResult {
    todo!()
}
