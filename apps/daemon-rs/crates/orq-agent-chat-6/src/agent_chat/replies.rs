//! Port of apps/daemon/src/agent-chat/replies.ts
//!
//! Reply subscriptions: the agent conversation protocol's reply half.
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
//! Restart: `waiting` (no waiter survives) and `claimed-by-waiter` (its answer died with the process) load as `notify`; once the
//! daemon's API is bound and BEFORE a new subscription is accepted, every open subscription is re-read: a bound turn that settled while the
//! daemon was down is claimed and delivered once; a `claimed-by-router` one is not claimed again, its persisted delivery is resumed
//! (deliveries post under fixed command ids, so the host's receipts dedupe a re-post). A message never saved to the queue (the request died
//! first) is dropped.
//!
//! Closures: a target closed before replying delivers "closed before replying"; one closed after a waiter took its reply still has that reply
//! re-delivered (kept in memory when it was handed out) should the call go away; a requester closed first drops its subscriptions and pending
//! deliveries (logged). Notices: an empty final reply, a failed or interrupted bound turn, a message discarded from the target's
//! queue. A delivery past `MAX_EXCHANGE_HOPS` (one past the hop of the message that asked) is delivered with the exchange-limit notice and outcome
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
use orq_agent_chat_1::agent_chat::lineage::{DeliveryListener, EnqueueOutcome, LineageError, LineageErrorCode, LineageService, LineageSessions, PostVeto};
use orq_agent_chat_2::agent_chat::waits::{WaitRelease, register_wait, wait_cycle_error, waits_on};
use orq_agent_chat_4::agent_chat::summary::{approval_pending_request_id, secret_pending_request_id};
use orq_agent_host_support_1::agent_host::store::files::atomic_write_file;
use orq_api_5::api_pkg::SessionSummary;
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    BuildThreadMessageInput, CallerPrincipal, CausedBy, ComposerContextRecord, DelegateAttentionKind, DelegateAttentionNoticeInput,
    MAX_EXCHANGE_HOPS, MAX_PENDING_REPLY_SUBSCRIPTIONS, MAX_TURN_INPUT_CHARS, ReplyNoticeKind, ReplySubscriptionDelivery,
    ReplySubscriptionReleaseResponse, ReplySubscriptionResponse, ReplyWaitNotifyReason, ReplyWaitResponse, ReplyWaitTurnState,
    STOP_CASCADED_ACTIVITY_KIND, THREAD_HEAD_LOOKUP_MAX, THREAD_HISTORY_MAX_TURNS, THREAD_MESSAGE_OVERHEAD_CHARS, ThreadHeadQuery,
    ThreadItem, ThreadLineageRelation, ThreadMessageOrigin, TurnState, agent_chat_routes,
    assistant_text_for_turn, build_thread_message, delegate_attention_context, delegate_attention_notice_text, exceeds_exchange_limit,
    parse_caused_by, parse_interrupt_cause, reply_delivery_context, reply_notice_text, thread_head_query_params, thread_message_context,
};
use orq_config_3::config_pkg::{
    CausedByRecord, InteractionModeRecord, MergeOutboxContextRecord, MergeOutboxEntry, MergeOutboxEntryKind, MergeOutboxEntryState,
    ReplyAttentionKind, ReplyAttentionNoticeRecord, ReplyDeliveryOutcome, ReplyDeliveryRecord, ReplyDeliveryState, ReplyExchangeRecord,
    ReplyOutbox, ReplyPostedRecord, ReplySubscriptionEnding, ReplySubscriptionOrigin, ReplySubscriptionRecord, ReplySubscriptionState,
    parse_reply_outbox, serialize_reply_outbox,
};
use orq_contracts_1::mcp::daemon_api_contract::{DaemonApi, DaemonMethod, DaemonRequestOptions};
use orq_mcp_1::mcp::errors::ToolError;
use rt::abort::AbortSignal;
use rt::console::{Logger, inspect_fields};
use rt::date::{self, Date};
use rt::events::Subscription;
use rt::time::Timer;
use rt::{Deferred, ErrorClass, Promise, crypto, fs, intl, json, path, str16};
use serde_json::{Map, Value, json as object};
use std::any::Any;
use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::future::Future;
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
    /// Its HTTP status (the routes answer `{error: {code, message}}`).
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
const DEFAULT_RECHECK_MS: i64 = 30_000;
/// Replies handed to waiters kept in memory, newest last, so a target closing afterwards does not lose them.
const HANDED_OUT_MEMORY: usize = 32;
/// Events a `/turn` command appends at most (meta, message, turn start): read back from its receipt seq.
const TURN_COMMAND_EVENTS: i64 = 3;
/// `done` subscriptions and final deliveries kept for repeats and late waits; older ones are pruned.
const DONE_MEMORY: usize = 200;
const MAX_IDEMPOTENCY_KEY_CHARS: usize = 180;
const MAX_WAIT_SECONDS: i64 = 600;
/// History pages read looking for a bound turn below the snapshot's window.
const HISTORY_PAGES: usize = 5;

// The router

/// An outbox record: one shared object, changed in place and compared by identity, as in TS.
type Shared<T> = Rc<RefCell<T>>;
type Sub = Shared<ReplySubscriptionRecord>;
type Delivery = Shared<ReplyDeliveryRecord>;
type Notice = Shared<ReplyAttentionNoticeRecord>;

/// One attached wait. `live` is the liveness token: false once its caller is gone (released, timed out, aborted); the router hands a result
/// only to a live waiter, else delivers it.
struct Waiter {
    sub: Sub,
    sub_id: String,
    live: Cell<bool>,
    /// What the waiting call gets; settled once.
    answer: Deferred<ReplyWaitResponse>,
    timer: RefCell<Option<ReplyTimer>>,
    /// The request's signal and the listener on it.
    abort: RefCell<Option<(AbortSignal, u64)>>,
    registration: WaitRelease,
}

/// When an inconclusive history lookup may run again, and its current delay.
#[derive(Clone, Copy)]
struct HistoryBackoff {
    next_at: i64,
    delay_ms: i64,
}

/// Passes over one chat at a time: per id, the tail of its passes, and whether one more is already queued on it.
#[derive(Default)]
struct PassChain {
    tail: RefCell<IndexMap<String, Promise<()>>>,
    queued: RefCell<IndexSet<String>>,
}
impl PassChain {
    /// Run `step` once every pass before it on `id` ended, never before the caller goes on; with one already queued, that one is answered.
    fn queue(self: &Rc<Self>, id: &str, step: impl Future<Output = ()> + 'static) -> Promise<()> {
        if !self.queued.borrow_mut().insert(id.to_owned()) {
            return self.tail.borrow().get(id).cloned().unwrap_or_else(|| Promise::resolved(()));
        }
        let done = Deferred::new();
        let before = self.tail.borrow_mut().insert(id.to_owned(), done.promise());
        let (this, id, pass) = (self.clone(), id.to_owned(), done.promise());
        rt::spawn(async move {
            if let Some(before) = before {
                before.await;
            }
            rt::promise::after_microtasks(1).await;
            this.queued.borrow_mut().shift_remove(&id);
            step.await;
            {
                let mut tail = this.tail.borrow_mut();
                if tail.get(&id).is_some_and(|last| last.ptr_eq(&done.promise())) {
                    tail.shift_remove(&id);
                }
            }
            done.resolve(());
        })
        .detach();
        pass
    }

    fn is_empty(&self) -> bool {
        self.tail.borrow().is_empty()
    }

    fn tails(&self) -> Vec<Promise<()>> {
        self.tail.borrow().values().cloned().collect()
    }
}

/// The reply router. What the delivery queue and the stop cascade call is its [`DeliveryListener`] (`attach_api`, `posted`, `discarded`,
/// `stop`, `post_veto`) and [`DelegateStopListener`] (`delegates_stopped`, `stop_requested`, `stop_resolved`).
pub struct ReplyRouter {
    /// Itself, for the listener methods, which take `&self`.
    me: Weak<Self>,
    opts: ReplyRouterOptions,
    api: RefCell<Option<Rc<dyn DaemonApi>>>,
    subs: RefCell<Vec<Sub>>,
    outbox_deliveries: RefCell<Vec<Delivery>>,
    notices: RefCell<Vec<Notice>>,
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
    /// Resolved once the boot reconciliation ran; new subscriptions wait for it.
    ready: RefCell<Option<Promise<()>>>,
    waiters: RefCell<IndexMap<String, Rc<Waiter>>>,
    /// The looks at a target's thread, per target.
    evaluations: Rc<PassChain>,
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
    /// The attention scans, per delegated child.
    attention_scans: Rc<PassChain>,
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
            evaluations: Rc::default(),
            handing: RefCell::default(),
            redelivering: RefCell::default(),
            resuming: RefCell::default(),
            history_backoff: RefCell::default(),
            seen: RefCell::default(),
            handed_out: RefCell::default(),
            in_flight: RefCell::default(),
            next_in_flight: Cell::default(),
            stopping: RefCell::default(),
            attention_scans: Rc::default(),
        })
    }

    // Lifecycle

    /// Read the outbox (missing: empty; unreadable: empty and read-only for this run; not a version-1 outbox: moved aside, empty), then turn
    /// every `waiting` and `claimed-by-waiter` subscription into `notify`: no waiter survives a restart. Never fails.
    pub async fn load(self: &Rc<Self>) {
        self.subs.take();
        self.outbox_deliveries.take();
        self.notices.take();
        self.outbox_rest.take();
        self.read_only.take();
        let file = &self.opts.outbox_file;
        let text = match fs::read_file_to_string(file).await {
            Ok(text) => text,
            Err(error) => {
                if error.code() != Some("ENOENT") {
                    self.set_read_only(format!("the reply outbox could not be read ({})", error.code().unwrap_or("unknown error")));
                }
                return;
            }
        };
        match json::parse(&text).and_then(|value| parse_reply_outbox(&value)) {
            Ok(mut outbox) => {
                self.subs.replace(std::mem::take(&mut outbox.subscriptions).into_iter().map(share).collect());
                self.outbox_deliveries.replace(std::mem::take(&mut outbox.deliveries).into_iter().map(share).collect());
                self.notices.replace(outbox.attention_notices.take().unwrap_or_default().into_iter().map(share).collect());
                self.outbox_rest.replace(outbox);
            }
            Err(error) => {
                let aside = format!("{file}.corrupt-{}", self.stamp().replace([':', '.'], "-"));
                match fs::rename(file, &aside).await {
                    Ok(()) => self.warn(&format!("[replies] the reply outbox is not readable ({}); moved it to {aside}", error.message())),
                    Err(_) => self.set_read_only("the reply outbox is corrupt and could not be moved aside".into()),
                }
                return;
            }
        }
        let mut changed = false;
        for sub in self.all_subs() {
            let mut sub = sub.borrow_mut();
            // The calls a reply was handed to died with the previous process: their releases never come. Holders are counted afresh, so a
            // re-sent call is the only one and its lost result delivers.
            if handed_to_waiter(&sub)
                && !flag(&sub.extra, "released")
                && (count(&sub.extra, "handOuts").unwrap_or(1) != 0 || count(&sub.extra, "lostHandOuts").unwrap_or(0) != 0)
            {
                set(&mut sub.extra, "handOuts", 0);
                set(&mut sub.extra, "lostHandOuts", 0);
                changed = true;
            }
            if matches!(sub.state, ReplySubscriptionState::Waiting | ReplySubscriptionState::ClaimedByWaiter) {
                sub.state = ReplySubscriptionState::Notify;
                sub.updated_at = Some(self.stamp());
                changed = true;
            }
        }
        if changed {
            self.persist().await;
        }
    }

    fn set_read_only(&self, why: String) {
        self.warn(&format!("[replies] {why}; reply subscriptions are off until the next restart"));
        self.read_only.replace(Some(why));
    }

    /// A bus event, while the API is bound.
    fn heard(self: &Rc<Self>, r#type: &str, payload: &Value) {
        let Some(id) = json::get_str(payload, &["id"]) else { return };
        if r#type == "agentChat.pending" {
            // A request opened or closed on a chat: a delegated child blocked on its user wakes its parent.
            if json::get_bool(payload, &["open"]) == Some(true) {
                self.track_pass(self.scan_attention(id));
            } else if let Some(request_id) = json::get_str(payload, &["requestId"]) {
                let (this, id, request_id) = (self.clone(), id.to_owned(), request_id.to_owned());
                self.track(async move {
                    this.attention_closed(&id, &request_id).await;
                    Ok(())
                });
            }
        }
        if self.open_subs().iter().any(|sub| sub.borrow().to_thread_id == id) && self.summary_moved(id) {
            self.evaluate(id).detach();
        }
        if self.is_closed(id) {
            let (this, requester) = (self.clone(), id.to_owned());
            self.track(async move {
                this.requester_closed(&requester).await;
                Ok(())
            });
            // A closed child's requests closed with it.
            if self.notices.borrow().iter().any(|notice| notice.borrow().from_thread_id == id) {
                self.track_pass(self.scan_attention(id));
            }
        }
    }

    /// Resolves once the boot reconciliation finished (tests, and every new subscription); at once before `attach_api`.
    pub fn when_ready(&self) -> Promise<()> {
        self.ready.borrow().clone().unwrap_or_else(|| Promise::resolved(()))
    }

    /// Every readable subscription, as it is now (tests, views).
    pub fn subscriptions(&self) -> Vec<ReplySubscriptionRecord> {
        self.subs.borrow().iter().map(copy).collect()
    }

    /// Every readable delivery, as it is now (tests, views).
    pub fn deliveries(&self) -> Vec<ReplyDeliveryRecord> {
        self.outbox_deliveries.borrow().iter().map(copy).collect()
    }

    // Subscribe

    /// `POST agent_chat_routes::reply_subscriptions(target_id)` (socket-only; every field socket-trusted; an agent principal must be
    /// `fromThreadId`); `raw` is the request body. Persists the subscription, then hands the message to the delivery queue under the
    /// subscription's `command_id`. Runs from the call on, awaited or not; a refusal is a [`ReplyError`].
    pub fn subscribe(self: &Rc<Self>, target_id: &str, raw: &Value, principal: Option<CallerPrincipal>) -> Promise<rt::Result<ReplySubscriptionResponse>> {
        let (this, target_id, raw) = (self.clone(), target_id.to_owned(), raw.clone());
        rt::spawn(async move { this.subscribe_now(&target_id, &raw, principal.as_ref()).await })
    }

    async fn subscribe_now(self: &Rc<Self>, target_id: &str, raw: &Value, principal: Option<&CallerPrincipal>) -> rt::Result<ReplySubscriptionResponse> {
        self.started().await?;
        if self.read_only.borrow().is_some() {
            return Err(ReplyError::new(
                "Orquester cannot save reply subscriptions right now; send without a reply, or try again after a restart.",
                ReplyErrorCode::HostUnavailable,
            )
            .into());
        }
        let invalid = |message: &str| -> rt::Error { ReplyError::new(message, ReplyErrorCode::InvalidCommand).into() };
        let not_found = |message: &str| -> rt::Error { ReplyError::new(message, ReplyErrorCode::ThreadNotFound).into() };
        // `null` reads as absent.
        let field = |key: &str| json::get(raw, &[key]).filter(|value| !value.is_null());
        let from_thread_id = field("fromThreadId").and_then(Value::as_str).filter(|id| (1..=200).contains(&str16::len(id)));
        let Some(from_thread_id) = from_thread_id else { return Err(invalid("fromThreadId must name the requesting chat.")) };
        if acts_as_another(principal, from_thread_id) {
            return Err(ReplyError::new("A chat may only ask for replies to itself.", ReplyErrorCode::PermissionDenied).into());
        }
        let Some(target) = self.opts.sessions.get(target_id) else { return Err(not_found("No chat session with that id.")) };
        if self.opts.sessions.get(from_thread_id).is_none() {
            return Err(not_found("The requesting chat is not open."));
        }
        if from_thread_id == target_id {
            return Err(invalid("A chat cannot ask itself for a reply."));
        }
        let waits = match field("reply").and_then(Value::as_str) {
            Some("wait") => true,
            Some("notify") => false,
            _ => return Err(invalid("reply must be \"wait\" or \"notify\".")),
        };
        let Some(input) = field("input").and_then(Value::as_str).filter(|input| !str16::trim(input).is_empty()) else {
            return Err(invalid("input must be a non-empty string."));
        };
        let length = str16::len(input);
        if length > MAX_TURN_INPUT_CHARS {
            return Err(invalid(&format!("input is {length} characters; at most {MAX_TURN_INPUT_CHARS} fit in a message.")));
        }
        let plan = match field("interactionMode").map(Value::as_str) {
            None | Some(Some("default")) => false,
            Some(Some("plan")) => true,
            Some(_) => return Err(invalid("interactionMode must be \"default\" or \"plan\".")),
        };
        let origin = match field("origin").map(|origin| origin.as_str().and_then(ReplySubscriptionOrigin::from_name)) {
            Some(None) => return Err(invalid("origin must be \"sent\", \"opened\" or \"delegated\".")),
            // `sent` is the default, and left out.
            origin => origin.flatten().filter(|origin| *origin != ReplySubscriptionOrigin::Sent),
        };
        let caused_by = field("causedBy").and_then(parse_caused_by).filter(|caused_by| caused_by.thread_id == from_thread_id);
        let Some(caused_by) = caused_by else { return Err(invalid("causedBy must be {threadId: fromThreadId, exchangeId, hop}.")) };
        if exceeds_exchange_limit(caused_by.hop) {
            return Err(ReplyError::new(
                format!("This exchange reached its limit of {MAX_EXCHANGE_HOPS} agent-caused turns; summarise for your user instead."),
                ReplyErrorCode::ExchangeLimit,
            )
            .into());
        }
        let key = match field("idempotencyKey") {
            None => None,
            Some(Value::String(key)) if !str16::trim(key).is_empty() && str16::len(key) <= MAX_IDEMPOTENCY_KEY_CHARS && !key.contains(':') => Some(key),
            Some(_) => return Err(invalid(&format!("idempotencyKey must be 1 to {MAX_IDEMPOTENCY_KEY_CHARS} characters, without \":\"."))),
        };
        if let Some(key) = key {
            let same = |sub: &ReplySubscriptionRecord| sub.from_thread_id == from_thread_id && sub.idempotency_key.as_ref() == Some(key);
            if let Some(known) = self.find_sub(same).map(|sub| copy(&sub)) {
                if known.to_thread_id != target_id {
                    return Err(ReplyError::new("That idempotencyKey names a subscription to another chat.", ReplyErrorCode::CommandRejected).into());
                }
                // `queued` would promise a reply that never comes; a repeat that waits hears so from its wait.
                if !waits && ended_unsent(&known) {
                    return Err(ReplyError::new(
                        "That message never ran (it was refused, discarded or stopped first), so no reply will come. Send it as a new message if it is still needed.",
                        ReplyErrorCode::CommandRejected,
                    )
                    .into());
                }
                return Ok(response_of(known));
            }
        }
        let attachments = field("attachments");
        if attachments.is_some_and(|list| !list.is_array()) {
            return Err(invalid("attachments must be a list."));
        }
        let context = match field("context") {
            None => vec![queue_chip(thread_message_context(from_thread_id))],
            Some(Value::Array(chips)) => chips.iter().enumerate().map(|(index, chip)| given_chip(index, chip)).collect::<Result<_, _>>()?,
            Some(_) => return Err(invalid("context must be a list.")),
        };
        // A wait that would close a cycle is refused before anything is saved or queued.
        if waits && waits_on(target_id, from_thread_id) {
            return Err(ReplyError::new(wait_cycle_error(target_id).message, ReplyErrorCode::WaitCycle).into());
        }
        let pending = self.open_subs().iter().filter(|sub| sub.borrow().from_thread_id == from_thread_id).count();
        if pending >= MAX_PENDING_REPLY_SUBSCRIPTIONS {
            return Err(ReplyError::new(
                format!("This chat already waits for {pending} replies (limit {MAX_PENDING_REPLY_SUBSCRIPTIONS}). Wait for some to arrive first."),
                ReplyErrorCode::ReplySubscriptionLimit,
            )
            .into());
        }

        let created_at = self.stamp();
        let id = self.new_id();
        let command_id = self.new_id();
        let sub = share(ReplySubscriptionRecord {
            id: id.clone(),
            from_thread_id: from_thread_id.to_owned(),
            to_thread_id: target_id.to_owned(),
            command_id: command_id.clone(),
            turn_id: None,
            state: if waits { ReplySubscriptionState::Waiting } else { ReplySubscriptionState::Notify },
            interaction_mode: if plan { InteractionModeRecord::Plan } else { InteractionModeRecord::Default },
            exchange: ReplyExchangeRecord { id: caused_by.exchange_id.clone(), hop: caused_by.hop },
            origin,
            idempotency_key: key.cloned(),
            // The queue entry is the subscription's command id: its first post is `command_id`, a retry `<commandId>:<n>`
            // (`attempt_command_id`); the binding follows the post that landed.
            queue_entry_id: Some(command_id.clone()),
            posted: None,
            ended: None,
            to_title: Some(target.title),
            created_at: created_at.clone(),
            updated_at: None,
            extra: Map::new(),
            key_order: Default::default(),
        });
        self.subs.borrow_mut().push(sub.clone());
        // Persisted BEFORE the message goes anywhere.
        if !self.persist().await {
            self.subs.borrow_mut().retain(|other| !Rc::ptr_eq(other, &sub));
            return Err(ReplyError::new("Orquester could not save the reply subscription; try again in a moment.", ReplyErrorCode::HostUnavailable).into());
        }
        let mut entry = MergeOutboxEntry {
            merge_id: command_id.clone(),
            parent_session_id: target_id.to_owned(),
            child_session_id: from_thread_id.to_owned(),
            input: input.to_owned(),
            queued_at: created_at,
            state: MergeOutboxEntryState::Queued,
            attempts: 0,
            kind: Some(MergeOutboxEntryKind::Message),
            steer: Some(origin.is_none()),
            caused_by: Some(caused_by_record(caused_by)),
            subscription_id: Some(id.clone()),
            context: Some(context),
            interaction_mode: plan.then_some(InteractionModeRecord::Plan),
            ..Default::default()
        };
        if let Some(attachments) = attachments.filter(|list| list.as_array().is_some_and(|list| !list.is_empty())) {
            entry.extra.insert("attachments".into(), attachments.clone());
        }
        let result = match self.opts.queue.clone().enqueue(entry).await {
            Ok(result) => result,
            Err(error) => {
                // Nothing was queued or posted: the subscription ends here, and the caller hears why.
                self.finish(&sub, ReplySubscriptionEnding::Refused);
                self.waiters.borrow_mut().shift_remove(&id);
                self.persist().await;
                return Err(match error.downcast_ref::<LineageError>() {
                    Some(refusal) => ReplyError::new(refusal.message.clone(), refusal.code.into()),
                    None => ReplyError::new("The message could not be sent; try again in a moment.", ReplyErrorCode::HostUnavailable),
                }
                .into());
            }
        };
        self.evaluate(target_id).detach();
        Ok(match result {
            EnqueueOutcome::Sent { seq } => ReplySubscriptionResponse {
                subscription_id: id,
                command_id,
                queue_entry_id: None,
                delivery: ReplySubscriptionDelivery::Sent,
                seq: Some(seq),
            },
            EnqueueOutcome::Queued => ReplySubscriptionResponse {
                subscription_id: id,
                queue_entry_id: Some(command_id.clone()),
                command_id,
                delivery: ReplySubscriptionDelivery::Queued,
                seq: None,
            },
        })
    }

    /// Refuses until the API is bound, then waits for the boot reconciliation.
    async fn started(&self) -> rt::Result<()> {
        let ready = self.bound()?;
        ready.await;
        // As a JS `await` of a settled promise: whatever the caller does right after the call comes first.
        rt::promise::after_microtasks(1).await;
        Ok(())
    }

    /// The boot reconciliation, once the API is bound.
    fn bound(&self) -> rt::Result<Promise<()>> {
        let ready = self.ready.borrow().clone().filter(|_| self.api.borrow().is_some());
        ready.ok_or_else(|| ReplyError::new("Orquester is still starting. Try again in a moment.", ReplyErrorCode::HostUnavailable).into())
    }

    // Wait

    /// `POST agent_chat_routes::reply_subscription_wait(target_id, subscription_id)`: attach the requester's waiter until the bound turn's
    /// reply, the timeout (`raw.timeoutSeconds`), or the bound turn needing the target's user. `opts.signal` ends it like the timeout. Runs
    /// from the call on, awaited or not; a refusal is a [`ReplyError`].
    pub fn wait(self: &Rc<Self>, target_id: &str, subscription_id: &str, raw: &Value, opts: ReplyWaitOptions) -> Promise<rt::Result<ReplyWaitResponse>> {
        // In flight (`when_idle`) until the waiter is attached or the wait answered at once, never while it is attached: that lasts until a
        // reply, a release or its timer.
        let attached = Deferred::new();
        self.track_pass(attached.promise());
        let (this, target_id, subscription_id, raw) = (self.clone(), target_id.to_owned(), subscription_id.to_owned(), raw.clone());
        rt::spawn(async move {
            let answer = this.wait_now(&target_id, &subscription_id, &raw, opts, &attached).await;
            attached.resolve(());
            answer
        })
    }

    async fn wait_now(
        self: &Rc<Self>,
        target_id: &str,
        subscription_id: &str,
        raw: &Value,
        opts: ReplyWaitOptions,
        attached: &Deferred<()>,
    ) -> rt::Result<ReplyWaitResponse> {
        self.started().await?;
        let shared = self.subscription(target_id, subscription_id)?;
        let sub = copy(&shared);
        if acts_as_another(opts.principal.as_ref(), &sub.from_thread_id) {
            return Err(ReplyError::new("Only the chat that asked may wait for this reply.", ReplyErrorCode::PermissionDenied).into());
        }
        let timeout_seconds = json::get_int(raw, &["timeoutSeconds"]).filter(|seconds| (1..=MAX_WAIT_SECONDS).contains(seconds));
        let Some(timeout_seconds) = timeout_seconds else {
            return Err(ReplyError::new(format!("timeoutSeconds must be a whole number from 1 to {MAX_WAIT_SECONDS}."), ReplyErrorCode::InvalidCommand).into());
        };
        let released = flag(&sub.extra, "released");
        let done = sub.state == ReplySubscriptionState::Done;
        // Asked before a stop of the requester: its reply is held for the user, never a message: said so, not `notify` (an agent acts on that
        // answer).
        if flag(&sub.extra, "stopHold")
            && (sub.state == ReplySubscriptionState::Notify || (sub.state == ReplySubscriptionState::Waiting && released))
        {
            return Ok(failed_answer(sub.turn_id.clone(), self.notice_text(NoticeText::StopHeld, &sub)));
        }
        if sub.state == ReplySubscriptionState::Notify {
            return Ok(notify_answer(ReplyWaitNotifyReason::Timeout));
        }
        if released {
            // Tombstoned: never attached, never taken back: the reply is (or will be) a message.
            if flag(&sub.extra, "unreadable") {
                let error = format!(
                    "The reply could not be read again after the call that took it went away; no message will follow. Read it with read_transcript {{sessionId: \"{}\"}}.",
                    sub.to_thread_id
                );
                return Ok(failed_answer(sub.turn_id, error));
            }
            if done && sub.ended.is_some() && !ended(&sub, ReplySubscriptionEnding::Delivered) && !ended(&sub, ReplySubscriptionEnding::Waiter) {
                return self.answer_for_ended(&shared).await;
            }
            return Ok(notify_answer(ReplyWaitNotifyReason::Timeout));
        }
        if done && sub.ended.is_some() && !ended(&sub, ReplySubscriptionEnding::Delivered) {
            return self.answer_for_ended(&shared).await;
        }
        if done || sub.state == ReplySubscriptionState::ClaimedByRouter {
            if ended(&sub, ReplySubscriptionEnding::Closed) {
                return Ok(ReplyWaitResponse::Closed);
            }
            // The turn settled before this waiter attached: the reply was queued for the requester, which is busy in this very tool call, so
            // it has not landed. Taken back, it is returned here.
            let taken = self.take_back(&shared).await?;
            return Ok(taken.map_or_else(|| notify_answer(ReplyWaitNotifyReason::Timeout), |taken| wait_response_of(&taken)));
        }
        if sub.state == ReplySubscriptionState::ClaimedByWaiter || self.waiters.borrow().contains_key(&sub.id) {
            return Err(ReplyError::new("Another wait already holds this reply.", ReplyErrorCode::CommandRejected).into());
        }
        let registration = register_wait(&sub.from_thread_id, &sub.to_thread_id).map_err(|error| match error.downcast_ref::<ToolError>() {
            Some(refusal) => ReplyError::new(refusal.message.clone(), ReplyErrorCode::WaitCycle).into(),
            None => error,
        })?;
        let waiter = Rc::new(Waiter {
            sub: shared,
            sub_id: sub.id.clone(),
            live: Cell::new(true),
            answer: Deferred::new(),
            timer: RefCell::default(),
            abort: RefCell::default(),
            registration,
        });
        self.waiters.borrow_mut().insert(sub.id, waiter.clone());
        let (this, timed) = (self.clone(), waiter.clone());
        let timer = self.set_timer(Box::new(move || this.give_up(&timed, ReplyWaitNotifyReason::Timeout)), timeout_seconds * 1000);
        waiter.timer.replace(Some(timer));
        if let Some(signal) = opts.signal {
            if signal.aborted() {
                self.give_up(&waiter, ReplyWaitNotifyReason::Timeout);
            } else {
                let (this, aborted) = (self.clone(), waiter.clone());
                let listener = signal.on_abort(move |_| this.give_up(&aborted, ReplyWaitNotifyReason::Timeout));
                waiter.abort.replace(Some((signal, listener)));
            }
        }
        self.evaluate(&sub.to_thread_id).detach();
        attached.resolve(());
        let answer = waiter.answer.promise();
        drop(waiter);
        Ok(answer.await)
    }

    fn set_timer(&self, f: Box<dyn FnOnce()>, ms: i64) -> ReplyTimer {
        match &self.opts.set_timer {
            Some(set_timer) => set_timer(f, ms),
            None => Rc::new(rt::time::set_timeout(ms, f)),
        }
    }

    fn clear_timer(&self, timer: ReplyTimer) {
        if let Some(clear_timer) = &self.opts.clear_timer {
            clear_timer(timer);
        } else if let Some(timer) = timer.downcast_ref::<Timer>() {
            timer.clear();
        }
    }

    /// End the wait with `response`: only the first counts.
    fn finish_wait(&self, waiter: &Rc<Waiter>, response: ReplyWaitResponse) {
        if waiter.answer.is_settled() {
            return;
        }
        waiter.live.set(false);
        self.forget_waiter(waiter);
        if let Some(timer) = waiter.timer.take() {
            self.clear_timer(timer);
        }
        if let Some((signal, listener)) = waiter.abort.take() {
            signal.off(listener);
        }
        waiter.registration.release();
        waiter.answer.resolve(response);
    }

    /// Take `waiter` off the list, when it is the one attached.
    fn forget_waiter(&self, waiter: &Rc<Waiter>) {
        let mut waiters = self.waiters.borrow_mut();
        if waiters.get(&waiter.sub_id).is_some_and(|attached| Rc::ptr_eq(attached, waiter)) {
            waiters.shift_remove(&waiter.sub_id);
        }
    }

    /// The router hands `waiter` its result.
    fn resolve_wait(&self, waiter: &Rc<Waiter>, result: &ReplyResult) {
        self.finish_wait(waiter, wait_response_of(result));
    }

    /// The waiter's CAS: `waiting → notify`. Lost to the router (it set `claimed-by-waiter` first), the router's result is on its way to the
    /// waiter, while it is live.
    fn give_up(self: &Rc<Self>, waiter: &Rc<Waiter>, reason: ReplyWaitNotifyReason) {
        let attached = self.waiter_of(&waiter.sub_id).is_some_and(|attached| Rc::ptr_eq(&attached, waiter));
        if waiter.answer.is_settled() || waiter.sub.borrow().state != ReplySubscriptionState::Waiting || !attached {
            return;
        }
        waiter.live.set(false);
        self.forget_waiter(waiter);
        self.to_notify(&waiter.sub);
        let (this, settled, persisted) = (self.clone(), waiter.clone(), self.persist());
        rt::spawn(async move {
            persisted.await;
            this.finish_wait(&settled, notify_answer(reason));
        })
        .detach();
        // Persisted `notify` can now be claimed by the router: look again (the turn may have settled).
        let target_id = waiter.sub.borrow().to_thread_id.clone();
        self.evaluate(&target_id).detach();
    }

    fn waiter_of(&self, sub_id: &str) -> Option<Rc<Waiter>> {
        self.waiters.borrow().get(sub_id).cloned()
    }

    fn to_notify(&self, sub: &Sub) {
        let mut sub = sub.borrow_mut();
        sub.state = ReplySubscriptionState::Notify;
        sub.updated_at = Some(self.stamp());
    }

    /// What a wait on a subscription that already ended answers, truthfully: the reply again when a wait already took it (it is never
    /// delivered as a message too); `closed`; or, for one that ended without a reply (dropped, refused, discarded), a `failed` answer saying
    /// no reply comes.
    async fn answer_for_ended(self: &Rc<Self>, shared: &Sub) -> rt::Result<ReplyWaitResponse> {
        let sub = copy(shared);
        if ended(&sub, ReplySubscriptionEnding::Closed) {
            return Ok(ReplyWaitResponse::Closed);
        }
        if ended(&sub, ReplySubscriptionEnding::Stopped) {
            let error = self.notice_text(NoticeText::Stopped, &sub);
            return Ok(unanswered(sub.turn_id, ReplyWaitTurnState::Interrupted, error));
        }
        if ended(&sub, ReplySubscriptionEnding::Waiter) {
            if let Some(notice) = text_of(&sub.extra, "answeredNotice") {
                return Ok(failed_answer(None, notice));
            }
            let result = self.read_handed_out(shared).await?.result;
            let sub = copy(shared);
            // Released while the reply was read (every holder gone): it is a message now.
            if flag(&sub.extra, "released") {
                return Ok(notify_answer(ReplyWaitNotifyReason::Timeout));
            }
            // It replied and closed, and the reply is gone: said so, and nobody holds it now.
            if matches!(result, Some(ReplyResult::Closed { after_reply: true })) {
                let error = reply_notice_text(ReplyNoticeKind::ClosedAfterReply, &self.title_of(&sub), &sub.to_thread_id, None);
                return Ok(failed_answer(sub.turn_id, error));
            }
            // A re-sent call (same idempotency key) is handed the reply again: one more holder.
            if let Some(result) = result.filter(|_| sub.state == ReplySubscriptionState::Done) {
                set(&mut shared.borrow_mut().extra, "handOuts", count(&sub.extra, "handOuts").unwrap_or(1).saturating_add(1));
                self.remember_handed_out(&sub.id, &result);
                self.persist().await;
                return Ok(wait_response_of(&result));
            }
            return Ok(failed_answer(sub.turn_id, "This reply was already returned to an earlier wait; no message will follow."));
        }
        Ok(failed_answer(None, "This exchange ended without a reply; no message will follow."))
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
        let (this, target_id, subscription_id) = (self.clone(), target_id.to_owned(), subscription_id.to_owned());
        rt::spawn(async move { this.release_now(&target_id, &subscription_id, principal.as_ref()).await })
    }

    async fn release_now(
        self: &Rc<Self>,
        target_id: &str,
        subscription_id: &str,
        principal: Option<&CallerPrincipal>,
    ) -> rt::Result<ReplySubscriptionReleaseResponse> {
        self.bound()?;
        let shared = self.subscription(target_id, subscription_id)?;
        if acts_as_another(principal, &shared.borrow().from_thread_id) {
            return Err(ReplyError::new("Only the chat that asked may release this wait.", ReplyErrorCode::PermissionDenied).into());
        }
        let waiter = self.waiter_of(subscription_id);
        if handed_to_waiter(&shared.borrow()) && waiter.is_none() {
            return self.release_handed_out(&shared).await;
        }
        set(&mut shared.borrow_mut().extra, "released", true);
        if let Some(waiter) = &waiter {
            waiter.live.set(false);
            self.forget_waiter(waiter);
        }
        let waiting = shared.borrow().state == ReplySubscriptionState::Waiting;
        if waiting {
            self.to_notify(&shared);
        }
        self.persist().await;
        // The caller is gone: its wait settles as `notify` (the reply comes as a message).
        if let Some(waiter) = &waiter {
            self.finish_wait(waiter, notify_answer(ReplyWaitNotifyReason::Timeout));
        }
        self.evaluate(target_id).detach();
        Ok(release_answer(waiter.is_some(), &shared))
    }

    /// A release after a waiter took the reply: one holder fewer. Once every call it was handed to is gone, the reply is re-delivered as a
    /// message: the tombstone and the delivery in ONE persisted write (no crash leaves a released record without its delivery). A reply that
    /// cannot be read again is recorded as such (`unreadable`), so no wait promises a message that never comes.
    async fn release_handed_out(self: &Rc<Self>, shared: &Sub) -> rt::Result<ReplySubscriptionReleaseResponse> {
        let held = {
            let mut sub = shared.borrow_mut();
            let lost = count(&sub.extra, "lostHandOuts").unwrap_or(0).saturating_add(1);
            set(&mut sub.extra, "lostHandOuts", lost);
            sub.note_keys();
            lost < count(&sub.extra, "handOuts").unwrap_or(1) || flag(&sub.extra, "released")
        };
        if held {
            // Another call still holds it (a re-sent call answered again), or it was already re-delivered.
            self.persist().await;
            return Ok(release_answer(false, shared));
        }
        set(&mut shared.borrow_mut().extra, "released", true);
        if let Some(existing) = self.delivery_of(shared) {
            // Taken back from the queue for a waiter: put back, with the tombstone, in one write (after a stop of the requester: a reply held
            // for the user, a notice still dropped).
            if existing.borrow().state == ReplyDeliveryState::Dropped {
                let stop_hold = flag(&shared.borrow().extra, "stopHold");
                let mut existing = existing.borrow_mut();
                if stop_hold && !carries_reply(existing.outcome) {
                    set(&mut existing.extra, "stopped", true);
                    self.finish(shared, ReplySubscriptionEnding::Stopped);
                } else {
                    existing.state = ReplyDeliveryState::Pending;
                    if stop_hold {
                        set(&mut existing.extra, "held", true);
                    }
                }
            }
            self.persist().await;
            self.hand(&existing).await;
            return Ok(release_answer(true, shared));
        }
        let delivered = self.redeliver(shared).await?;
        Ok(release_answer(delivered, shared))
    }

    /// Re-deliver a released reply a waiter took: read it again and claim it for the router, the delivery and the tombstone in one write. A
    /// target closed since is no reason to lose the reply: the requester still gets its text (the reply this process handed out); only a
    /// reply that can no longer be read at all becomes a notice that the target closed after replying. A read that fails is retried by the
    /// safety re-check (`recheck_now`), up to [`MAX_REDELIVERY_READS`] reads that actually ran; only then is the reply `unreadable` (a later
    /// wait says no message follows). True once the delivery is recorded.
    async fn redeliver(self: &Rc<Self>, sub: &Sub) -> rt::Result<bool> {
        let id = sub.borrow().id.clone();
        if !self.redelivering.borrow_mut().insert(id.clone()) {
            return Ok(false);
        }
        let delivered = self.redeliver_now(sub, &id).await;
        self.redelivering.borrow_mut().shift_remove(&id);
        delivered
    }

    async fn redeliver_now(self: &Rc<Self>, sub: &Sub, id: &str) -> rt::Result<bool> {
        let notice = text_of(&sub.borrow().extra, "answeredNotice").map(|text| ReplyResult::Notice { text });
        let ReadResult { result, read } = match notice {
            Some(notice) => ReadResult { result: Some(notice), read: true },
            None => self.read_handed_out(sub).await?,
        };
        if self.delivery_of(sub).is_some() || !handed_to_waiter(&sub.borrow()) {
            return Ok(false);
        }
        let Some(result) = result else {
            // A look that read nothing (the history lookup is backing off) is not a failed read, but the release's tombstone and holder count
            // are saved now, so a restart still re-delivers it.
            if read {
                let rereads = count(&sub.borrow().extra, "rereads").unwrap_or(0).saturating_add(1);
                set(&mut sub.borrow_mut().extra, "rereads", rereads);
                if rereads >= MAX_REDELIVERY_READS {
                    set(&mut sub.borrow_mut().extra, "unreadable", true);
                    self.warn(&format!(
                        "[replies] a released reply could not be read again; not re-delivered {}",
                        inspect_fields(&[("subscriptionId", id.into())])
                    ));
                }
            }
            self.persist().await;
            return Ok(false);
        };
        // `claim_for_router` persists the claim, the delivery and the tombstone together.
        let delivery = self.claim_for_router(sub, &result).await;
        if self.delivery_of(sub).is_some() {
            self.handed_out.borrow_mut().shift_remove(id);
            self.deliver(delivery).await;
            return Ok(true);
        }
        // No delivery: the requester closed or was stopped (`claim_for_router` recorded the end, and with it the tombstone and the counts,
        // which memory keeps as written), or the write failed and nothing was recorded: the re-check tries again.
        Ok(false)
    }

    /// Released replies still to be re-delivered (a read failed): the safety re-check retries them.
    fn pending_redeliveries(&self) -> Vec<Sub> {
        let owed = |sub: &Sub| {
            let record = sub.borrow();
            flag(&record.extra, "released") && handed_to_waiter(&record) && !flag(&record.extra, "unreadable")
        };
        self.all_subs().into_iter().filter(|sub| owed(sub) && self.delivery_of(sub).is_none()).collect()
    }

    /// A reply the router queued for a requester whose waiter attached only afterwards. Taken back (CAS on the delivery: a `pending` one
    /// is marked `dropped` before it is handed; a `queued` one is retracted from the queue in the requester's lane) and returned to the
    /// waiter, or `None` once a post of it may have started, or for a notice.
    async fn take_back(self: &Rc<Self>, sub: &Sub) -> rt::Result<Option<ReplyResult>> {
        let Some(delivery) = self.delivery_of(sub) else { return Ok(None) };
        let id = delivery.borrow().id.clone();
        let handing = || self.handing.borrow().contains(&id);
        let released = || flag(&sub.borrow().extra, "released");
        if delivery.borrow().extra.get("notice") == Some(&Value::Bool(true)) || handing() || !undelivered(delivery.borrow().state) {
            return Ok(None);
        }
        let result = self.read_result(sub).await?.result;
        // The waiting call may have been released meanwhile: a cancelled waiter never receives the reply.
        let Some(result) = result.filter(|result| matches!(result, ReplyResult::Turn { .. }) && !released()) else { return Ok(None) };
        if handing() {
            return Ok(None);
        }
        let queued = delivery.borrow().state == ReplyDeliveryState::Queued;
        if queued {
            let entry_id = delivery_entry_id(&delivery.borrow());
            if !self.opts.queue.clone().retract(&entry_id).await {
                return Ok(None);
            }
            if released() {
                // Released while the entry came out of the queue: it goes back in, as a message.
                delivery.borrow_mut().state = ReplyDeliveryState::Pending;
                self.persist().await;
                self.hand(&delivery).await;
                return Ok(None);
            }
        }
        if !undelivered(delivery.borrow().state) {
            return Ok(None);
        }
        delivery.borrow_mut().state = ReplyDeliveryState::Dropped;
        self.finish(sub, ReplySubscriptionEnding::Waiter);
        set(&mut sub.borrow_mut().extra, "handOuts", 1);
        let sub_id = sub.borrow().id.clone();
        self.remember_handed_out(&sub_id, &result);
        self.persist().await;
        Ok(Some(result))
    }

    // Attention: a delegated child blocked on its user

    /// A delegated child (lineage `delegate`, its parent waiting for its reply: an open `notify` or `waiting` subscription) opened a
    /// question, approval or secret request and is blocked on it: one short notice turn goes to the parent, per request id, ever, through the
    /// delivery queue (kind `reply`, a fixed command id, queued while the parent is busy). Each notice is persisted BEFORE it is handed, so a
    /// restart neither loses nor repeats it; one whose request closes before it is posted is taken back. Serialized per child, one pass
    /// queued at most.
    fn scan_attention(self: &Rc<Self>, child_id: &str) -> Promise<()> {
        let (this, id) = (self.clone(), child_id.to_owned());
        self.attention_scans.queue(child_id, async move {
            if let Err(error) = this.scan_attention_now(&id).await {
                this.warn(&format!("[replies] could not look at a delegated chat's open requests {error:?}"));
            }
        })
    }

    /// The parent's open subscription to its delegated child `child_id` the notice rides (its newest), and the child.
    fn attention_subscription(&self, child_id: &str) -> Option<(ReplySubscriptionRecord, SessionSummary)> {
        let child = self.opts.sessions.get(child_id)?;
        let lineage = child.lineage.as_ref().filter(|lineage| lineage.relation == ThreadLineageRelation::Delegate)?;
        if self.is_closed(&lineage.parent_thread_id) {
            return None;
        }
        let mut subs: Vec<ReplySubscriptionRecord> = self.open_subs().iter().map(copy).collect();
        subs.retain(|sub| sub.to_thread_id == child_id && sub.from_thread_id == lineage.parent_thread_id && unclaimed(sub.state));
        rt::sort::sort_by(&mut subs, |a, b| intl::locale_compare(&a.created_at, &b.created_at));
        Some((subs.pop()?, child))
    }

    async fn scan_attention_now(self: &Rc<Self>, child_id: &str) -> rt::Result<()> {
        let Some(api) = self.api() else { return Ok(()) };
        if self.stopped.get() || self.read_only.borrow().is_some() {
            return Ok(());
        }
        if self.is_closed(child_id) {
            // Its requests closed with it: nothing unposted about it is worth a turn any more.
            self.retract_notices(|notice| notice.from_thread_id == child_id).await;
            return Ok(());
        }
        let found = self.attention_subscription(child_id);
        let about = |notice: &ReplyAttentionNoticeRecord| notice.from_thread_id == child_id;
        let unposted = self.notices.borrow().iter().any(|notice| about(&notice.borrow()) && undelivered(notice.borrow().state));
        if found.is_none() && !unposted {
            return Ok(());
        }
        let (requests, running) = open_requests_of(&*api, child_id).await;
        // Requests that closed meanwhile (answered, dismissed, timed out) take their unposted notices with them.
        let open: HashSet<&str> = requests.iter().map(|request| request.request_id.as_str()).collect();
        self.retract_notices(|notice| about(notice) && !open.contains(notice.request_id.as_str())).await;
        let Some((sub, child)) = found else { return Ok(()) };
        let known: HashSet<String> =
            self.notices.borrow().iter().filter(|notice| about(&notice.borrow())).map(|notice| notice.borrow().request_id.clone()).collect();
        let fresh = requests.iter().filter(|request| !known.contains(&request.request_id));
        let created: Vec<Notice> = fresh.map(|request| share(self.make_notice(&sub, &child, request, running.as_ref()))).collect();
        if created.is_empty() {
            return Ok(());
        }
        self.notices.borrow_mut().extend(created.iter().cloned());
        // Persisted BEFORE anything is handed: a crash after this re-hands them under the same ids.
        if !self.persist().await {
            self.notices.borrow_mut().retain(|notice| !created.iter().any(|own| Rc::ptr_eq(own, notice)));
            return Ok(());
        }
        for notice in &created {
            self.hand_notice(notice).await;
        }
        Ok(())
    }

    /// One notice: the hop after the child's running turn (`running` is its exchange), past the cap marked as such.
    fn make_notice(
        &self,
        sub: &ReplySubscriptionRecord,
        child: &SessionSummary,
        request: &OpenRequest,
        running: Option<&CausedBy>,
    ) -> ReplyAttentionNoticeRecord {
        let hop = running.filter(|running| running.exchange_id == sub.exchange.id).map_or(sub.exchange.hop, |running| running.hop).saturating_add(1);
        let mut text = delegate_attention_notice_text(DelegateAttentionNoticeInput {
            title: &child.title,
            session_id: &child.id,
            request_id: &request.request_id,
            kind: request.kind,
            quote: &request.quote,
        });
        if exceeds_exchange_limit(hop) {
            text = format!("{text}\n\n{}", reply_notice_text(ReplyNoticeKind::ExchangeLimit, &child.title, &child.id, None));
        }
        let id = self.new_id();
        ReplyAttentionNoticeRecord {
            id: id.clone(),
            subscription_id: sub.id.clone(),
            to_thread_id: sub.from_thread_id.clone(),
            from_thread_id: child.id.clone(),
            request_id: request.request_id.clone(),
            kind: match request.kind {
                DelegateAttentionKind::Question => ReplyAttentionKind::Question,
                DelegateAttentionKind::Approval => ReplyAttentionKind::Approval,
                DelegateAttentionKind::Secret => ReplyAttentionKind::Secret,
            },
            command_id: id,
            input: message_from(ThreadMessageOrigin::Attention, &child.title, &child.id, &child.project_path, &text),
            interaction_mode: sub.interaction_mode,
            caused_by: CausedByRecord { thread_id: child.id.clone(), exchange_id: sub.exchange.id.clone(), hop: hop.min(MAX_EXCHANGE_HOPS + 1) },
            state: ReplyDeliveryState::Pending,
            created_at: self.stamp(),
            updated_at: None,
            extra: Map::new(),
        }
    }

    /// Into the parent's delivery queue (kind `reply`, its fixed id): only a `pending` notice, never twice at once.
    async fn hand_notice(self: &Rc<Self>, shared: &Notice) {
        let notice = copy(shared);
        if notice.state != ReplyDeliveryState::Pending || !self.handing.borrow_mut().insert(notice.id.clone()) {
            return;
        }
        let id = notice.id.clone();
        self.hand_notice_now(shared, notice).await;
        self.handing.borrow_mut().shift_remove(&id);
    }

    async fn hand_notice_now(self: &Rc<Self>, shared: &Notice, notice: ReplyAttentionNoticeRecord) {
        if self.is_closed(&notice.to_thread_id) || self.is_closed(&notice.from_thread_id) {
            self.settle_notice(shared, ReplyDeliveryState::Dropped);
            self.persist().await;
            return;
        }
        let entry = MergeOutboxEntry {
            merge_id: notice.command_id,
            parent_session_id: notice.to_thread_id,
            context: Some(vec![queue_chip(delegate_attention_context(&notice.from_thread_id))]),
            child_session_id: notice.from_thread_id,
            input: notice.input,
            queued_at: notice.created_at,
            state: MergeOutboxEntryState::Queued,
            attempts: 0,
            kind: Some(MergeOutboxEntryKind::Reply),
            caused_by: Some(notice.caused_by),
            // Bound to the subscription: posted only as a new turn, at the parent's next idle point.
            subscription_id: Some(notice.subscription_id),
            interaction_mode: plan_only(notice.interaction_mode),
            ..Default::default()
        };
        match self.opts.queue.clone().enqueue(entry).await {
            Ok(result) => {
                // An immediate post already marked it delivered (`posted`).
                let mut notice = shared.borrow_mut();
                if notice.state == ReplyDeliveryState::Pending {
                    notice.state = handed_state(result);
                }
            }
            // Stays `pending`: the safety re-check (or the next boot) hands it again under the same id.
            Err(error) => self.warn(&format!(
                "[replies] an attention notice could not be queued yet {}",
                inspect_fields(&[("noticeId", notice.id.into()), ("error", error.message().into())])
            )),
        }
        shared.borrow_mut().updated_at = Some(self.stamp());
        self.persist().await;
    }

    fn settle_notice(&self, notice: &Notice, state: ReplyDeliveryState) {
        let mut notice = notice.borrow_mut();
        notice.state = state;
        notice.updated_at = Some(self.stamp());
    }

    /// The notices `which` selects that have not been posted: taken back from the queue and dropped, so a parent is never woken for a request
    /// that closed (answered, or its chat closed) first. A notice being handed right now, or one whose post already started, is left to land.
    async fn retract_notices(self: &Rc<Self>, which: impl Fn(&ReplyAttentionNoticeRecord) -> bool) {
        let mut changed = false;
        for shared in self.all_notices() {
            let notice = copy(&shared);
            if !which(&notice) || self.handing.borrow().contains(&notice.id) {
                continue;
            }
            let taken = match notice.state {
                ReplyDeliveryState::Pending => true,
                ReplyDeliveryState::Queued => self.opts.queue.clone().retract(&notice.command_id).await,
                _ => false,
            };
            if taken {
                self.settle_notice(&shared, ReplyDeliveryState::Dropped);
                changed = true;
            }
        }
        if changed {
            self.persist().await;
        }
    }

    /// `agentChat.pending` closed `request_id` on `child_id`: its notice, if not posted yet, is taken back.
    async fn attention_closed(self: &Rc<Self>, child_id: &str, request_id: &str) {
        self.retract_notices(|notice| notice.from_thread_id == child_id && notice.request_id == request_id).await;
    }

    /// Every notice addressed to `requester_id` and not yet posted: dropped (the requester closed). True when there was one.
    async fn drop_notices_to(&self, requester_id: &str) -> bool {
        let mut changed = false;
        for shared in self.all_notices() {
            let notice = copy(&shared);
            if notice.to_thread_id != requester_id || !undelivered(notice.state) {
                continue;
            }
            if notice.state == ReplyDeliveryState::Queued {
                self.opts.queue.clone().drop_entry(&notice.command_id).await;
            }
            self.settle_notice(&shared, ReplyDeliveryState::Dropped);
            changed = true;
        }
        changed
    }

    /// The children worth a look for open requests: a delegate with an open subscription from its parent, asking now.
    fn attention_candidates(&self) -> IndexSet<String> {
        let mut ids = IndexSet::new();
        for sub in self.open_subs() {
            let (state, from, to) = {
                let sub = sub.borrow();
                (sub.state, sub.from_thread_id.clone(), sub.to_thread_id.clone())
            };
            if !unclaimed(state) {
                continue;
            }
            let Some(child) = self.opts.sessions.get(&to).filter(|child| delegated_by(child, &from)) else { continue };
            if child.has_pending_approvals == Some(true) || child.has_pending_user_input == Some(true) {
                ids.insert(child.id);
            }
        }
        ids
    }

    /// Notices persisted and never handed, or handed and missing from the queue (a write that did not land): handed again.
    async fn resume_notices(self: &Rc<Self>) {
        for shared in self.all_notices() {
            let (state, command_id) = (shared.borrow().state, shared.borrow().command_id.clone());
            if state == ReplyDeliveryState::Queued && !self.opts.queue.has(&command_id) {
                // Every post and discard is recorded here first, so this is a queue write that did not land: handed again under the same id
                // (the host's receipt dedupes a re-post).
                shared.borrow_mut().state = ReplyDeliveryState::Pending;
            }
            self.hand_notice(&shared).await;
        }
    }

    // Reconciliation and evaluation

    /// Once the API is bound: every open subscription and every pending delivery, re-read.
    async fn reconcile(self: &Rc<Self>) -> rt::Result<()> {
        for shared in self.open_subs() {
            let sub = copy(&shared);
            if sub.state == ReplySubscriptionState::ClaimedByRouter {
                self.resume_claimed(&shared).await?;
                continue;
            }
            if sub.posted.is_none() && !self.opts.queue.has(sub_entry_id(&sub)) {
                // Never posted and not in the queue: the request died before its message was saved (a post or a discard is recorded here
                // before the entry leaves the queue).
                self.warn(&format!(
                    "[replies] a subscription whose message was never saved was dropped {}",
                    inspect_fields(&[("subscriptionId", sub.id.into())])
                ));
                self.finish(&shared, ReplySubscriptionEnding::Dropped);
                self.persist().await;
            }
        }
        for shared in self.all_deliveries() {
            let delivery = copy(&shared);
            if delivery.state == ReplyDeliveryState::Pending {
                self.hand(&shared).await;
            } else if delivery.state == ReplyDeliveryState::Queued && !self.opts.queue.has(&delivery_entry_id(&delivery)) {
                // Every post and discard is recorded here first, so this is a queue write that did not land: hand it again under the same id
                // (the host's receipt dedupes a re-post).
                self.warn(&format!(
                    "[replies] a queued reply missing from the delivery queue is queued again {}",
                    inspect_fields(&[("deliveryId", delivery.id.into())])
                ));
                shared.borrow_mut().state = ReplyDeliveryState::Pending;
                self.hand(&shared).await;
            }
        }
        // A released reply whose re-delivery was not recorded yet (its read failed): tried again.
        for sub in self.pending_redeliveries() {
            self.redeliver(&sub).await?;
        }
        // Attention notices persisted and not yet in the queue are handed (again, under their ids); every child with one unposted, or asking
        // its user now, is looked at afresh: a request that opened or closed while the daemon was down is found here, never only by a bus
        // event.
        self.resume_notices().await;
        let mut children: IndexSet<String> = self
            .notices
            .borrow()
            .iter()
            .map(|notice| notice.borrow())
            .filter(|notice| undelivered(notice.state))
            .map(|notice| notice.from_thread_id.clone())
            .collect();
        children.extend(self.attention_candidates());
        settled(children.iter().map(|id| self.scan_attention(id)).collect()).await;
        for requester in self.open_ids(|sub| &sub.from_thread_id) {
            if self.is_closed(&requester) {
                self.requester_closed(&requester).await;
            }
        }
        settled(self.open_ids(|sub| &sub.to_thread_id).iter().map(|id| self.evaluate(id)).collect()).await;
        Ok(())
    }

    /// A `claimed-by-router` subscription: its persisted delivery resumes, never a second claim. One without a delivery record (written by a
    /// build before claim and record were one write) has its result read again, at boot and on every safety re-check, so it is never stranded.
    async fn resume_claimed(self: &Rc<Self>, sub: &Sub) -> rt::Result<()> {
        let id = sub.borrow().id.clone();
        if !self.resuming.borrow_mut().insert(id.clone()) {
            return Ok(());
        }
        let resumed = self.resume_claimed_now(sub).await;
        self.resuming.borrow_mut().shift_remove(&id);
        resumed
    }

    async fn resume_claimed_now(self: &Rc<Self>, sub: &Sub) -> rt::Result<()> {
        if let Some(delivery) = self.delivery_of(sub) {
            let pending = delivery.borrow().state == ReplyDeliveryState::Pending;
            if pending {
                self.hand(&delivery).await;
            } else if self.finish_delivered(sub) {
                self.persist().await;
            }
            return Ok(());
        }
        // The bound turn's result now; `None` while it cannot be read.
        let Some(result) = self.read_result(sub).await?.result else { return Ok(()) };
        let delivery = self.claim_for_router(sub, &result).await;
        self.deliver(delivery).await;
        Ok(())
    }

    /// The bound turn's result now, for a subscription already claimed.
    async fn read_result(&self, shared: &Sub) -> rt::Result<ReadResult> {
        let sub = copy(shared);
        let nothing = |read| Ok(ReadResult { result: None, read });
        if self.is_closed(&sub.to_thread_id) {
            return Ok(ReadResult { result: Some(ReplyResult::Closed { after_reply: false }), read: true });
        }
        let Some(api) = self.api() else { return nothing(false) };
        // The head first: a bound turn still running has no result yet, and that needs no window.
        if !matches!(running_bound_turns(&*api, &sub.to_thread_id, std::slice::from_ref(shared)).await?, Ahead::Undecided) {
            return nothing(true);
        }
        let Ok(thread) = read_thread(&*api, &sub.to_thread_id).await else { return nothing(true) };
        let snap = ThreadView::read(thread)?;
        if let Some(turn) = self.bound_turn(shared, &snap) {
            let result = turn.is_settled().then(|| turn_result(&snap.items, snap.last_error.as_deref(), turn, steer_of(&sub)));
            return Ok(ReadResult { result, read: true });
        }
        Ok(match self.look_outside_window(&*api, &sub, &snap).await? {
            Outside::Found(result) => ReadResult { result, read: true },
            outside => ReadResult { result: None, read: !matches!(outside, Outside::Unknown { deferred: true }) },
        })
    }

    /// The reply a waiter already took, for handing it out again: read afresh while the target is open; once it closed (its thread can no
    /// longer be read), the reply this process handed out, or, without one, the target closed after replying.
    async fn read_handed_out(&self, sub: &Sub) -> rt::Result<ReadResult> {
        let (id, target_id) = (sub.borrow().id.clone(), sub.borrow().to_thread_id.clone());
        if !self.is_closed(&target_id) {
            return self.read_result(sub).await;
        }
        let handed = self.handed_out.borrow().get(&id).cloned();
        Ok(ReadResult { result: Some(handed.unwrap_or(ReplyResult::Closed { after_reply: true })), read: true })
    }

    /// Keep the reply a waiter was handed (the newest [`HANDED_OUT_MEMORY`]).
    fn remember_handed_out(&self, sub_id: &str, result: &ReplyResult) {
        if !matches!(result, ReplyResult::Turn { .. }) {
            return;
        }
        let mut handed_out = self.handed_out.borrow_mut();
        handed_out.shift_remove(sub_id);
        handed_out.insert(sub_id.to_owned(), result.clone());
        while handed_out.len() > HANDED_OUT_MEMORY {
            handed_out.shift_remove_index(0);
        }
    }

    /// A bound turn missing from the snapshot may only have left its retained window (lazy boot, retention): looked up in the indexed history
    /// (`GET …/history`, a few pages) before anything is concluded.
    async fn look_outside_window(&self, api: &dyn DaemonApi, sub: &ReplySubscriptionRecord, snap: &ThreadView) -> rt::Result<Outside> {
        let posted = sub.posted.as_ref();
        if posted.is_none_or(|posted| posted.message_id.is_none()) && sub.turn_id.is_none() {
            return Ok(Outside::Unknown { deferred: false });
        }
        let Some(bounds) = snap.history.as_ref().filter(|bounds| json::truthy_opt(bounds.get("hasOlder"))) else { return Ok(Outside::Absent) };
        // Recency: the message was posted after the oldest turn the window still holds, so its turn would be in the window: its absence there
        // is conclusive (a rewind), no history read.
        let oldest = snap.turns.first().and_then(|turn| turn.requested_at.as_deref());
        let posted_at = posted.and_then(|posted| text_of(&posted.extra, "at"));
        if let (Some(oldest), Some(posted_at)) = (oldest, posted_at)
            && date::parse(&posted_at) >= date::parse(oldest)
        {
            return Ok(Outside::Absent);
        }
        // An inconclusive lookup is not repeated on every look: it backs off (1 min, doubling to 1 h).
        let backoff = self.history_backoff.borrow().get(&sub.id).copied();
        let now_ms = self.now_ms();
        if backoff.is_some_and(|backoff| now_ms < backoff.next_at) {
            return Ok(Outside::Unknown { deferred: true });
        }
        // A cursor missing altogether says nothing about older pages: only a `null` one means there are none.
        let first_cursor = bounds.get("beforeCursor").filter(|_| json::truthy_opt(bounds.get("indexed"))).cloned();
        let outcome = match first_cursor {
            Some(cursor) => read_history_for(api, sub, cursor).await?,
            None => Outside::Unknown { deferred: false },
        };
        if matches!(outcome, Outside::Unknown { .. }) {
            let delay_ms = backoff.map_or(HISTORY_RETRY_MIN_MS, |backoff| backoff.delay_ms * 2).min(HISTORY_RETRY_MAX_MS);
            self.history_backoff.borrow_mut().insert(sub.id.clone(), HistoryBackoff { next_at: now_ms + delay_ms, delay_ms });
        } else {
            self.history_backoff.borrow_mut().shift_remove(&sub.id);
        }
        Ok(outcome)
    }

    /// Whether a target's summary moved since its last evaluation (latest turn, its state, open requests, session status): a bus event that
    /// changes none of them needs no thread read.
    fn summary_moved(&self, target_id: &str) -> bool {
        let key = match self.opts.sessions.get(target_id) {
            Some(summary) => {
                let turn = summary.latest_turn.iter().flatten().next();
                json::stringify(&object!([
                    turn.and_then(|turn| turn.turn_id.as_deref()),
                    turn.map(|turn| turn.state.as_str()),
                    summary.has_pending_approvals == Some(true),
                    summary.has_pending_user_input == Some(true),
                    summary.chat_session_status.map(|status| status.as_str()),
                ]))
            }
            None => "closed".to_owned(),
        };
        let mut seen = self.seen.borrow_mut();
        if seen.get(target_id) == Some(&key) {
            return false;
        }
        seen.insert(target_id.to_owned(), key);
        true
    }

    /// Resolves once nothing is in flight: every target's evaluation has finished, every step started without an awaiting caller (a delivery,
    /// a requester's closure, a wait still attaching) is done, and the queued outbox writes have landed. It loops while work keeps arriving.
    /// It waits for in-flight work only, never for timers: an attached waiter, its timeout and the safety re-check's next tick are not work
    /// in flight. What the delivery queue does with a handed delivery afterwards is the queue's (`LineageService::when_idle`).
    pub async fn when_idle(&self) {
        while self.has_work_in_flight() {
            let mut waiting = self.evaluations.tails();
            waiting.extend(self.attention_scans.tails());
            waiting.extend(self.in_flight.borrow().values().cloned());
            waiting.push(self.writes.borrow().clone());
            settled(waiting).await;
            // What the settled steps left to run runs before the next look.
            rt::promise::after_microtasks(1).await;
        }
    }

    /// True while a step is in flight (see [`Self::when_idle`]).
    pub fn has_work_in_flight(&self) -> bool {
        !self.evaluations.is_empty() || !self.attention_scans.is_empty() || !self.in_flight.borrow().is_empty() || self.pending_writes.get() > 0
    }

    /// Run a step nobody awaits, counted as in flight until it settles ([`Self::when_idle`]); a failure is only logged.
    fn track(self: &Rc<Self>, step: impl Future<Output = rt::Result<()>> + 'static) -> Promise<()> {
        let number = self.next_in_flight.get();
        self.next_in_flight.set(number + 1);
        let done = Deferred::new();
        self.in_flight.borrow_mut().insert(number, done.promise());
        let (this, tracked) = (self.clone(), done.promise());
        rt::spawn(async move {
            if let Err(error) = step.await {
                this.warn(&format!("[replies] a background step failed {error:?}"));
            }
            this.in_flight.borrow_mut().shift_remove(&number);
            done.resolve(());
        })
        .detach();
        tracked
    }

    fn track_pass(self: &Rc<Self>, pass: Promise<()>) {
        self.track(async move {
            pass.await;
            Ok(())
        });
    }

    /// Look at a target's thread for its open subscriptions: serialized per target, one pass queued at most.
    fn evaluate(self: &Rc<Self>, target_id: &str) -> Promise<()> {
        let (this, id) = (self.clone(), target_id.to_owned());
        self.evaluations.queue(target_id, async move {
            if let Err(error) = this.evaluate_now(&id).await {
                this.warn(&format!("[replies] could not look at a target's reply {error:?}"));
            }
        })
    }

    /// The target's subscriptions nobody has claimed.
    fn unclaimed_of(&self, target_id: &str) -> Vec<Sub> {
        let wanted = |sub: &ReplySubscriptionRecord| sub.to_thread_id == target_id && unclaimed(sub.state);
        self.all_subs().into_iter().filter(|sub| wanted(&sub.borrow())).collect()
    }

    /// The message of a subscription, when it is still queued, never runs.
    async fn drop_unposted(&self, sub: &Sub) {
        let entry_id = {
            let sub = sub.borrow();
            sub.posted.is_none().then(|| sub_entry_id(&sub).to_owned())
        };
        if let Some(entry_id) = entry_id {
            self.opts.queue.clone().drop_entry(&entry_id).await;
        }
    }

    async fn claim_and_deliver(self: &Rc<Self>, sub: &Sub, result: &ReplyResult) {
        let delivery = self.claim(sub, result).await;
        self.deliver(delivery).await;
    }

    async fn evaluate_now(self: &Rc<Self>, target_id: &str) -> rt::Result<()> {
        let Some(api) = self.api().filter(|_| !self.stopped.get()) else { return Ok(()) };
        // Past the maximum age: no reply came; the requester hears so and its slot is freed.
        for sub in self.unclaimed_of(target_id) {
            if self.age_ms(&sub.borrow().created_at) > MAX_SUBSCRIPTION_AGE_MS {
                // Its message, if still queued, never runs: the requester is told no reply will come.
                self.drop_unposted(&sub).await;
                let text = self.notice_text(NoticeText::Expired, &copy(&sub));
                self.claim_and_deliver(&sub, &ReplyResult::Notice { text }).await;
            }
        }
        let subs = self.unclaimed_of(target_id);
        if subs.is_empty() {
            return Ok(());
        }
        if self.is_closed(target_id) {
            for sub in subs {
                self.drop_unposted(&sub).await;
                self.claim_and_deliver(&sub, &ReplyResult::Closed { after_reply: false }).await;
            }
            return Ok(());
        }
        // The head first: while every posted message's turn is found still running, it decides alone (the same as the loop below decides on a
        // snapshot holding those turns) and the window is not read. A turn that settled, or one the head cannot place, takes the whole
        // snapshot.
        let posted: Vec<Sub> = subs.iter().filter(|sub| sub.borrow().posted.is_some()).cloned().collect();
        // Nothing posted yet (every message still queued): nothing a read could decide.
        if posted.is_empty() {
            return Ok(());
        }
        // If the host went away just after accepting the post, retry the receipt read. A steer has no turn of its own for the
        // opening-message hash fallback to find.
        let mut rebound = false;
        for sub in &posted {
            let receipt = {
                let sub = sub.borrow();
                let unbound = sub.posted.as_ref().filter(|receipt| sub.turn_id.is_none() && receipt.message_id.is_none());
                unbound.map(|receipt| (receipt.command_id.clone(), receipt.seq))
            };
            let Some((command_id, seq)) = receipt else { continue };
            let binding = self.binding_of(target_id, &command_id, seq).await;
            if binding.turn_id.is_none() && binding.message_id.is_none() {
                continue;
            }
            let mut sub = sub.borrow_mut();
            if binding.turn_id.is_some() {
                sub.turn_id = binding.turn_id;
            }
            if let Some(receipt) = &mut sub.posted {
                receipt.message_id = binding.message_id.or(receipt.message_id.take());
                receipt.steer_message_id = binding.steer_message_id.or(receipt.steer_message_id.take());
            }
            rebound = true;
        }
        if rebound {
            self.persist().await;
        }
        match running_bound_turns(&*api, target_id, &posted).await? {
            Ahead::Unreadable => return Ok(()),
            Ahead::Running { asking, turns } => {
                let mut moved = false;
                for (sub, turn_id) in turns {
                    moved |= bind_turn(&sub, turn_id.as_deref());
                    // The turn this message caused asks the target's user something.
                    if asking {
                        self.needs_input(&sub);
                    }
                }
                if moved {
                    self.persist().await;
                }
                return Ok(());
            }
            Ahead::Undecided => {}
        }
        let Ok(thread) = read_thread(&*api, target_id).await else { return Ok(()) };
        let asking = asks_user(&thread)?;
        let snap = ThreadView::read(thread)?;
        let mut dirty = false;
        for shared in &subs {
            let sub = copy(shared);
            if sub.posted.is_none() || !unclaimed(sub.state) {
                continue;
            }
            let Some(turn) = self.bound_turn(shared, &snap) else {
                if sub.turn_id.is_some() || sub.posted.as_ref().is_some_and(|posted| posted.message_id.is_some()) {
                    match self.look_outside_window(&*api, &sub, &snap).await? {
                        Outside::Found(result) => {
                            if let Some(result) = result {
                                self.claim_and_deliver(shared, &result).await;
                            }
                            continue;
                        }
                        Outside::Unknown { .. } => continue,
                        Outside::Absent => {}
                    }
                }
                if self.binding_lost(&sub, &snap) {
                    // Rewound away, or never identifiable: no reply will come for it.
                    let text = self.notice_text(NoticeText::Lost, &sub);
                    self.claim_and_deliver(shared, &ReplyResult::Notice { text }).await;
                }
                continue;
            };
            dirty |= bind_turn(shared, turn.turn_id.as_deref());
            if turn.state == Some(TurnState::Interrupted) && self.stopped_by_cascade(&sub, &snap, turn) {
                // Interrupted because the chat that asked was stopped, but heard of only now (the stop's own ending was not written): it wakes
                // nobody either.
                let waiter = self.waiter_of(&sub.id);
                self.finish(shared, ReplySubscriptionEnding::Stopped);
                dirty = true;
                if let Some(waiter) = waiter {
                    self.resolve_wait(&waiter, &ReplyResult::Notice { text: self.notice_text(NoticeText::Stopped, &sub) });
                }
            } else if turn.is_settled() {
                let result = turn_result(&snap.items, snap.last_error.as_deref(), turn, steer_of(&sub));
                self.claim_and_deliver(shared, &result).await;
            } else if asking {
                // The turn this message caused asks the target's user something: the waiter returns, the subscription stays `notify`.
                self.needs_input(shared);
            }
        }
        if dirty {
            self.persist().await;
        }
        Ok(())
    }

    /// The bound turn waits on the target's user: an attached waiter returns.
    fn needs_input(self: &Rc<Self>, sub: &Sub) {
        let waiter = self.waiter_of(&sub.borrow().id);
        if let Some(waiter) = waiter {
            self.give_up(&waiter, ReplyWaitNotifyReason::NeedsInput);
        }
    }

    /// Whether the delegate stop cascade interrupted `turn` (its [`STOP_CASCADED_ACTIVITY_KIND`] row on that turn): the requester, or a chat
    /// above it, was stopped. Only for a delegate link: the cascade follows nothing else.
    fn stopped_by_cascade(&self, sub: &ReplySubscriptionRecord, snap: &ThreadView, turn: &TurnView) -> bool {
        self.opts.sessions.get(&sub.to_thread_id).is_some_and(|target| delegated_by(&target, &sub.from_thread_id))
            && snap.items.iter().any(|item| {
                json::get_str(item, &["kind"]) == Some("activity")
                    && json::get_str(item, &["activityKind"]) == Some(STOP_CASCADED_ACTIVITY_KIND)
                    && json::get_str(item, &["turnId"]) == turn.turn_id.as_deref()
                    && json::get(item, &["payload"]).and_then(parse_interrupt_cause).is_some()
            })
    }

    /// The turn a posted message opened: by its recorded turn id, else by the user message the command appended (`Turn::user_message_id`).
    /// Without a recorded message (the receipt's events could not be read back): the requester's turn at this exchange hop whose own user
    /// message is this very text (by hash, never a `reply: "none"` message's turn, whose header differs) and that no other subscription
    /// holds, oldest first.
    fn bound_turn<'s>(&self, shared: &Sub, snap: &'s ThreadView) -> Option<&'s TurnView> {
        let sub = shared.borrow();
        if sub.turn_id.is_some()
            && let Some(by_id) = snap.turns.iter().find(|turn| turn.turn_id == sub.turn_id)
        {
            return Some(by_id);
        }
        let posted = sub.posted.as_ref()?;
        if posted.message_id.is_some() {
            return snap.turns.iter().find(|turn| turn.user_message_id == posted.message_id);
        }
        let input_hash = text_of(&posted.extra, "inputHash").filter(|_| sub.turn_id.is_none())?;
        let held: HashSet<String> = self
            .subs
            .borrow()
            .iter()
            .filter(|other| !Rc::ptr_eq(other, shared))
            .map(|other| other.borrow())
            .filter(|other| other.to_thread_id == sub.to_thread_id)
            .filter_map(|other| other.turn_id.clone())
            .collect();
        let sent_text = |id: &str| {
            let message = |item: &&Value| json::get_str(item, &["kind"]) == Some("message") && json::get_str(item, &["id"]) == Some(id);
            snap.items.iter().find(message).and_then(|item| json::get_str(item, &["text"]))
        };
        snap.turns.iter().find(|turn| {
            let same_exchange = turn.caused_by.as_ref().is_some_and(|caused_by| {
                caused_by.thread_id == sub.from_thread_id && caused_by.exchange_id == sub.exchange.id && caused_by.hop == sub.exchange.hop
            });
            same_exchange
                && !turn.turn_id.as_ref().is_some_and(|id| held.contains(id))
                && turn.user_message_id.as_deref().and_then(sent_text).is_some_and(|text| hash_text(str16::trim(text)) == input_hash)
        })
    }

    /// A posted message's turn is gone for good: its user message and its turn are both absent from the thread (a rewind), or it could not be
    /// identified at all for [`UNBOUND_GRACE_MS`].
    fn binding_lost(&self, sub: &ReplySubscriptionRecord, snap: &ThreadView) -> bool {
        let posted = sub.posted.as_ref();
        if let Some(message_id) = posted.and_then(|posted| posted.message_id.as_deref()) {
            return !snap.turns.iter().any(|turn| turn.user_message_id.as_deref() == Some(message_id))
                && !snap.items.iter().any(|item| json::get_str(item, &["id"]) == Some(message_id));
        }
        if sub.turn_id.is_some() {
            return !snap.turns.iter().any(|turn| turn.turn_id == sub.turn_id);
        }
        let posted_at = posted.and_then(|posted| text_of(&posted.extra, "at"));
        self.age_ms(posted_at.as_deref().unwrap_or(&sub.created_at)) > UNBOUND_GRACE_MS
    }

    /// What the command `command_id` opened, from its receipt's events: the user message of a new turn, or the running turn and the user
    /// message that steered it.
    async fn binding_of(&self, target_id: &str, command_id: &str, seq: i64) -> Binding {
        let Some(api) = self.api() else { return Binding::default() };
        let query = IndexMap::from([("after".to_owned(), (seq - TURN_COMMAND_EVENTS).max(0).to_string())]);
        let opts = DaemonRequestOptions { query: Some(query), ..Default::default() };
        let Ok(res) = api.request(DaemonMethod::Get, &agent_chat_routes::thread(target_id), opts).await else { return Binding::default() };
        if res.status >= 400 || json::get_str(&res.body, &["kind"]) != Some("events") {
            return Binding::default();
        }
        let own = |r#type: &str, event: &Value| {
            json::get_str(event, &["commandId"]) == Some(command_id) && json::get_str(event, &["type"]) == Some(r#type)
        };
        let events = json::get_array(&res.body, &["events"]).map(Vec::as_slice).unwrap_or_default();
        let message_id = |event: &Value| json::get_str(event, &["payload", "messageId"]).map(str::to_owned);
        if let Some(start) = events.iter().find(|event| own("thread.turn-start-requested", event)) {
            return Binding { message_id: message_id(start), ..Default::default() };
        }
        let by_user = |event: &&Value| own("thread.message-sent", event) && json::get_str(event, &["payload", "role"]) == Some("user");
        match events.iter().find(by_user) {
            Some(message) => match json::get_str(message, &["payload", "turnId"]) {
                Some(turn_id) => Binding { turn_id: Some(turn_id.to_owned()), steer_message_id: message_id(message), message_id: None },
                None => Binding { message_id: message_id(message), ..Default::default() },
            },
            None => Binding::default(),
        }
    }

    // Claiming and delivering

    /// The router's CAS on a settled (or ended) bound turn, persisted before any effect: a failed write aborts it (state restored; the next
    /// look tries again). A LIVE waiter is handed the result; a waiter released meanwhile is not, and the result is delivered instead.
    /// Returns the delivery of a router claim (`None` otherwise): the caller hands it ([`Self::deliver`]) now or, inside another chat's lane,
    /// outside it.
    async fn claim(self: &Rc<Self>, shared: &Sub, result: &ReplyResult) -> Option<Delivery> {
        let sub = copy(shared);
        if !unclaimed(sub.state) {
            return None;
        }
        if flag(&sub.extra, "stopHold") && !completed(result) {
            // Stopped with the chat that asked: no notice wakes it (a completed reply is held instead).
            let waiter = self.waiter_of(&sub.id);
            self.finish(shared, ReplySubscriptionEnding::Stopped);
            self.persist().await;
            if let Some(waiter) = waiter {
                self.resolve_wait(&waiter, &ReplyResult::Notice { text: self.notice_text(NoticeText::Stopped, &sub) });
            }
            return None;
        }
        let waiter = if sub.state == ReplySubscriptionState::Waiting && !flag(&sub.extra, "released") { self.waiter_of(&sub.id) } else { None };
        if let Some(waiter) = waiter.filter(|waiter| waiter.live.get()) {
            {
                let mut sub = shared.borrow_mut();
                sub.state = ReplySubscriptionState::ClaimedByWaiter;
                sub.updated_at = Some(self.stamp());
            }
            if !self.persist().await {
                shared.borrow_mut().state = ReplySubscriptionState::Waiting;
                return None;
            }
            if waiter.live.get() {
                self.resolve_wait(&waiter, result);
                let closed = matches!(result, ReplyResult::Closed { .. });
                self.finish(shared, if closed { ReplySubscriptionEnding::Closed } else { ReplySubscriptionEnding::Waiter });
                self.remember_handed_out(&sub.id, result);
                {
                    let mut sub = shared.borrow_mut();
                    set(&mut sub.extra, "handOuts", 1);
                    if let ReplyResult::Notice { text } = result {
                        set(&mut sub.extra, "answeredNotice", text.as_str());
                    }
                }
                self.persist().await;
                return None;
            }
            // Released while the claim was written: nobody reads that answer, so it is delivered.
            shared.borrow_mut().state = ReplySubscriptionState::Notify;
        }
        self.claim_for_router(shared, result).await
    }

    /// `waiting | notify → claimed-by-router` and the delivery record in ONE persisted write, so no crash leaves a claim without its
    /// delivery. A requester already closed drops it instead; one stopped meanwhile gets a completed reply held for the user, and nothing
    /// about any other end.
    async fn claim_for_router(self: &Rc<Self>, shared: &Sub, result: &ReplyResult) -> Option<Delivery> {
        // One delivery per subscription, whoever claims (a boot reconciliation and a re-check may resume the same claim at once): an existing
        // record is handed, never a second one made.
        if let Some(existing) = self.delivery_of(shared) {
            return Some(existing);
        }
        let sub = copy(shared);
        if self.is_closed(&sub.from_thread_id) {
            self.warn(&format!(
                "[replies] the requester closed before its reply arrived; dropped {}",
                inspect_fields(&[("subscriptionId", sub.id.into())])
            ));
            self.finish(shared, ReplySubscriptionEnding::Dropped);
            self.persist().await;
            return None;
        }
        let stop_hold = flag(&sub.extra, "stopHold");
        if stop_hold && !completed(result) {
            self.finish(shared, ReplySubscriptionEnding::Stopped);
            self.persist().await;
            return None;
        }
        let mut delivery = self.make_delivery(&sub, result);
        // The chat that asked was stopped while it waited: the reply waits for the user.
        if stop_hold {
            set(&mut delivery.extra, "held", true);
        }
        let delivery = share(delivery);
        {
            let mut sub = shared.borrow_mut();
            sub.state = ReplySubscriptionState::ClaimedByRouter;
            sub.updated_at = Some(self.stamp());
            if matches!(result, ReplyResult::Closed { .. }) {
                sub.note_keys();
                sub.ended = Some(ReplySubscriptionEnding::Closed.as_str().to_owned());
            }
        }
        self.outbox_deliveries.borrow_mut().push(delivery.clone());
        if !self.persist().await {
            shared.borrow_mut().state = sub.state;
            self.outbox_deliveries.borrow_mut().retain(|other| !Rc::ptr_eq(other, &delivery));
            return None;
        }
        Some(delivery)
    }

    /// The delivery step of a claim.
    async fn deliver(self: &Rc<Self>, claimed: Option<Delivery>) {
        if let Some(delivery) = claimed {
            self.hand(&delivery).await;
        }
    }

    fn make_delivery(&self, sub: &ReplySubscriptionRecord, result: &ReplyResult) -> ReplyDeliveryRecord {
        let id = self.new_id();
        let title = self.title_of(sub);
        let project = self.opts.sessions.get(&sub.to_thread_id).map(|target| target.project_path).unwrap_or_default();
        // The running turn may belong to a different exchange. Advance the requester's own hop.
        let hop = sub.exchange.hop.saturating_add(1);
        let notice = |kind, error: Option<&str>| reply_notice_text(kind, &title, &sub.to_thread_id, error);
        let (mut outcome, mut text) = match result {
            ReplyResult::Closed { after_reply } => {
                (ReplyDeliveryOutcome::Closed, notice(if *after_reply { ReplyNoticeKind::ClosedAfterReply } else { ReplyNoticeKind::Closed }, None))
            }
            ReplyResult::Notice { text } => (ReplyDeliveryOutcome::Failed, text.clone()),
            ReplyResult::Turn { state: ReplyWaitTurnState::Failed, error, .. } => {
                (ReplyDeliveryOutcome::Failed, notice(ReplyNoticeKind::Failed, error.as_deref()))
            }
            ReplyResult::Turn { state: ReplyWaitTurnState::Interrupted, error, .. } => {
                (ReplyDeliveryOutcome::Interrupted, notice(ReplyNoticeKind::Interrupted, error.as_deref()))
            }
            ReplyResult::Turn { reply, .. } if reply.is_empty() => (ReplyDeliveryOutcome::Empty, notice(ReplyNoticeKind::Empty, None)),
            ReplyResult::Turn { reply, .. } => (ReplyDeliveryOutcome::Reply, cut_reply(reply, &sub.to_thread_id)),
        };
        if exceeds_exchange_limit(hop) {
            outcome = ReplyDeliveryOutcome::ExchangeLimit;
            text = format!("{text}\n\n{}", notice(ReplyNoticeKind::ExchangeLimit, None));
        }
        // An answer that beat its waiter to the queue must stay available for `take_back`.
        let steers = outcome == ReplyDeliveryOutcome::Reply
            && sub.state == ReplySubscriptionState::Notify
            && matches!(sub.origin, None | Some(ReplySubscriptionOrigin::Sent));
        let mut extra = Map::new();
        // A notice is never taken back by a late waiter: it carries no reply.
        if !matches!(result, ReplyResult::Turn { .. }) {
            set(&mut extra, "notice", true);
        }
        ReplyDeliveryRecord {
            id: id.clone(),
            subscription_id: sub.id.clone(),
            to_thread_id: sub.from_thread_id.clone(),
            from_thread_id: sub.to_thread_id.clone(),
            command_id: id.clone(),
            queue_entry_id: Some(id),
            turn_id: if let ReplyResult::Turn { turn_id, .. } = result { turn_id.clone() } else { None },
            outcome,
            steer: steers.then_some(true),
            input: message_from(ThreadMessageOrigin::Reply, &title, &sub.to_thread_id, &project, &text),
            interaction_mode: sub.interaction_mode,
            caused_by: CausedByRecord {
                thread_id: sub.to_thread_id.clone(),
                exchange_id: sub.exchange.id.clone(),
                hop: hop.min(MAX_EXCHANGE_HOPS + 1),
            },
            state: ReplyDeliveryState::Pending,
            created_at: self.stamp(),
            delivered_at: None,
            extra,
            key_order: Default::default(),
        }
    }

    /// Into the requester's delivery queue (kind `reply`, a fixed id). Only a `pending` delivery, and never twice at once (`handing`).
    async fn hand(self: &Rc<Self>, shared: &Delivery) {
        let delivery = copy(shared);
        if delivery.state != ReplyDeliveryState::Pending || !self.handing.borrow_mut().insert(delivery.id.clone()) {
            return;
        }
        let id = delivery.id.clone();
        self.hand_now(shared, delivery).await;
        self.handing.borrow_mut().shift_remove(&id);
    }

    async fn hand_now(self: &Rc<Self>, shared: &Delivery, delivery: ReplyDeliveryRecord) {
        let sub = self.find_sub(|sub| sub.id == delivery.subscription_id);
        if self.is_closed(&delivery.to_thread_id) {
            shared.borrow_mut().state = ReplyDeliveryState::Dropped;
            if let Some(sub) = sub.filter(|sub| sub.borrow().state != ReplySubscriptionState::Done) {
                self.finish(&sub, ReplySubscriptionEnding::Dropped);
            }
            self.warn(&format!(
                "[replies] the requester closed before its reply arrived; dropped {}",
                inspect_fields(&[("deliveryId", delivery.id.into())])
            ));
            self.persist().await;
            return;
        }
        let held = delivery.extra.get("held") == Some(&Value::Bool(true));
        let entry = MergeOutboxEntry {
            merge_id: delivery_entry_id(&delivery),
            parent_session_id: delivery.to_thread_id,
            context: Some(vec![queue_chip(reply_delivery_context(&delivery.from_thread_id))]),
            child_session_id: delivery.from_thread_id,
            input: delivery.input,
            queued_at: delivery.created_at,
            // Held after a stop: it waits for the user's Deliver now, never for an idle point.
            state: if held { MergeOutboxEntryState::Failed } else { MergeOutboxEntryState::Queued },
            error: held.then(|| HELD_AFTER_STOP_TEXT.to_owned()),
            held: held.then_some(true),
            attempts: 0,
            kind: Some(MergeOutboxEntryKind::Reply),
            steer: delivery.steer,
            caused_by: Some(delivery.caused_by),
            subscription_id: Some(delivery.subscription_id),
            interaction_mode: plan_only(delivery.interaction_mode),
            key_order: if held { rt::KeyOrder::of(&["mergeId", "parentSessionId", "childSessionId", "input", "queuedAt", "state", "error", "held"]) } else { Default::default() },
            ..Default::default()
        };
        match self.opts.queue.clone().enqueue(entry).await {
            Ok(result) => {
                // An immediate post already marked it delivered (`posted`).
                let mut delivery = shared.borrow_mut();
                if delivery.state == ReplyDeliveryState::Pending {
                    delivery.state = handed_state(result);
                }
            }
            Err(error) => {
                // Stays `pending`: the safety re-check (or the next boot) hands it again under the same id.
                self.warn(&format!(
                    "[replies] a reply could not be queued yet {}",
                    inspect_fields(&[("deliveryId", delivery.id.into()), ("error", error.message().into())])
                ));
                self.persist().await;
                return;
            }
        }
        if let Some(sub) = sub {
            self.finish_delivered(&sub);
        }
        self.persist().await;
    }

    /// A requester closed: its open subscriptions (and their waiters) and undelivered replies are dropped (logged).
    async fn requester_closed(self: &Rc<Self>, requester_id: &str) {
        if !self.is_closed(requester_id) {
            return;
        }
        let mut changed = false;
        for shared in self.open_subs() {
            let sub = copy(&shared);
            if sub.from_thread_id != requester_id || sub.state == ReplySubscriptionState::ClaimedByRouter {
                continue;
            }
            let waiter = self.waiter_of(&sub.id);
            self.finish(&shared, ReplySubscriptionEnding::Dropped);
            // Its wait ends now, its registration released (the chat that waited is gone).
            if let Some(waiter) = waiter {
                self.resolve_wait(&waiter, &ReplyResult::Closed { after_reply: false });
            }
            changed = true;
        }
        for shared in self.all_deliveries() {
            let delivery = copy(&shared);
            if delivery.to_thread_id != requester_id || !undelivered(delivery.state) {
                continue;
            }
            if delivery.state == ReplyDeliveryState::Queued {
                self.opts.queue.clone().drop_entry(&delivery_entry_id(&delivery)).await;
            }
            shared.borrow_mut().state = ReplyDeliveryState::Dropped;
            changed = true;
        }
        changed |= self.drop_notices_to(requester_id).await;
        if changed {
            self.warn(&format!(
                "[replies] a requester closed: its pending replies were dropped {}",
                inspect_fields(&[("requesterId", requester_id.into())])
            ));
            self.persist().await;
        }
    }

    // Helpers

    fn all_subs(&self) -> Vec<Sub> {
        self.subs.borrow().clone()
    }

    fn all_deliveries(&self) -> Vec<Delivery> {
        self.outbox_deliveries.borrow().clone()
    }

    fn all_notices(&self) -> Vec<Notice> {
        self.notices.borrow().clone()
    }

    fn open_subs(&self) -> Vec<Sub> {
        self.subs.borrow().iter().filter(|sub| sub.borrow().state != ReplySubscriptionState::Done).cloned().collect()
    }

    /// One end of every open subscription, each chat once.
    fn open_ids(&self, end: impl Fn(&ReplySubscriptionRecord) -> &String) -> IndexSet<String> {
        self.open_subs().iter().map(|sub| end(&sub.borrow()).clone()).collect()
    }

    fn find_sub(&self, wanted: impl Fn(&ReplySubscriptionRecord) -> bool) -> Option<Sub> {
        self.subs.borrow().iter().find(|sub| wanted(&sub.borrow())).cloned()
    }

    /// The subscription a route names.
    fn subscription(&self, target_id: &str, subscription_id: &str) -> rt::Result<Sub> {
        let found = self.find_sub(|sub| sub.id == subscription_id && sub.to_thread_id == target_id);
        found.ok_or_else(|| ReplyError::new("No reply subscription with that id for this session.", ReplyErrorCode::ThreadNotFound).into())
    }

    /// The subscription's delivery record, if one was made.
    fn delivery_of(&self, sub: &Sub) -> Option<Delivery> {
        let sub = sub.borrow();
        self.outbox_deliveries.borrow().iter().find(|delivery| delivery.borrow().subscription_id == sub.id).cloned()
    }

    fn api(&self) -> Option<Rc<dyn DaemonApi>> {
        self.api.borrow().clone()
    }

    /// A tab missing from the records, once they are known to have loaded.
    fn is_closed(&self, session_id: &str) -> bool {
        self.opts.sessions_loaded.as_ref().is_none_or(|loaded| loaded()) && self.opts.sessions.get(session_id).is_none()
    }

    fn finish(&self, sub: &Sub, ending: ReplySubscriptionEnding) {
        let mut sub = sub.borrow_mut();
        self.history_backoff.borrow_mut().shift_remove(&sub.id);
        sub.state = ReplySubscriptionState::Done;
        sub.ended = Some(ending.as_str().to_owned());
        sub.updated_at = Some(self.stamp());
    }

    /// Its delivery is in the queue (or landed): done, unless it was already.
    fn finish_delivered(&self, sub: &Sub) -> bool {
        let (done, closed) = (sub.borrow().state == ReplySubscriptionState::Done, ended(&sub.borrow(), ReplySubscriptionEnding::Closed));
        if !done {
            self.finish(sub, if closed { ReplySubscriptionEnding::Closed } else { ReplySubscriptionEnding::Delivered });
        }
        !done
    }

    fn title_of(&self, sub: &ReplySubscriptionRecord) -> String {
        let title = self.opts.sessions.get(&sub.to_thread_id).map(|target| target.title);
        title.or_else(|| sub.to_title.clone()).unwrap_or_else(|| sub.to_thread_id.clone())
    }

    /// The sentence a requester reads when no reply will come ([`ReplyResult::Notice`]).
    fn notice_text(&self, kind: NoticeText, sub: &ReplySubscriptionRecord) -> String {
        let title = one_line(&self.title_of(sub));
        let title = if title.is_empty() { "Untitled" } else { &title };
        let look = format!("Read what it did with read_transcript {{sessionId: \"{}\"}}.", sub.to_thread_id);
        match kind {
            NoticeText::Discarded => format!("Your message to \"{title}\" was discarded from its queue before it ran, so no reply will come."),
            NoticeText::Lost => format!(
                "Orquester lost track of the turn your message to \"{title}\" started (it was rewound, or could not be identified), so no reply will come. {look}"
            ),
            NoticeText::StopHeld => format!(
                "You were stopped after asking \"{title}\", so its reply is not delivered as a message: when it comes, it is held for the user to deliver or discard. {look}"
            ),
            NoticeText::StopWait => format!(
                "You were stopped while waiting for \"{title}\". Its reply, if one comes, is held for the user and not delivered on its own. {look}"
            ),
            NoticeText::Stopped => format!("\"{title}\" was stopped together with the chat that asked, so no reply will come. {look}"),
            NoticeText::Expired => format!(
                "No reply from \"{title}\" came within {} days; Orquester stopped waiting for it. {look}",
                MAX_SUBSCRIPTION_AGE_MS / 86_400_000
            ),
        }
    }

    /// How long ago `iso` was; 0 for a time that does not read.
    fn age_ms(&self, iso: &str) -> i64 {
        date::parse_ms(iso).map_or(0, |at| self.now_ms() - at)
    }

    fn now(&self) -> Date {
        self.opts.now.as_ref().map_or_else(Date::now, |now| now())
    }

    fn now_ms(&self) -> i64 {
        self.now().ms().unwrap_or_default()
    }

    fn stamp(&self) -> String {
        self.now().to_iso_string().unwrap_or_default()
    }

    fn new_id(&self) -> String {
        self.opts.new_id.as_ref().map_or_else(crypto::random_uuid, |new_id| new_id())
    }

    fn warn(&self, line: &str) {
        if let Some(logger) = &self.opts.logger {
            logger.warn(line);
        }
    }

    fn arm_recheck(self: &Rc<Self>) {
        let ms = self.opts.recheck_ms.unwrap_or(DEFAULT_RECHECK_MS);
        if ms <= 0 || self.stopped.get() || self.recheck.borrow().is_some() {
            return;
        }
        let weak = Rc::downgrade(self);
        let timer = rt::time::set_interval(ms, move || {
            let Some(this) = weak.upgrade() else { return };
            let router = this.clone();
            this.track(async move {
                router.recheck_now().await;
                Ok(())
            });
        });
        self.recheck.replace(Some(timer.unref()));
    }

    /// The safety re-check's pass (run by its timer; tests call it directly instead of waiting).
    pub async fn recheck_now(self: &Rc<Self>) {
        if self.stopped.get() {
            return;
        }
        let mut work: Vec<Promise<()>> = Vec::new();
        for delivery in self.all_deliveries() {
            let this = self.clone();
            work.push(rt::spawn(async move { this.hand(&delivery).await }));
        }
        for sub in self.open_subs() {
            let claimed = sub.borrow().state == ReplySubscriptionState::ClaimedByRouter;
            if claimed {
                let this = self.clone();
                work.push(rt::spawn(async move {
                    let _ = this.resume_claimed(&sub).await;
                }));
            }
        }
        for sub in self.pending_redeliveries() {
            let this = self.clone();
            work.push(rt::spawn(async move {
                let _ = this.redeliver(&sub).await;
            }));
        }
        for notice in self.all_notices() {
            let this = self.clone();
            work.push(rt::spawn(async move { this.hand_notice(&notice).await }));
        }
        work.extend(self.attention_candidates().iter().map(|id| self.scan_attention(id)));
        // Closures no bus event reported (tabs closed before the records loaded) are found here too.
        for id in self.open_ids(|sub| &sub.from_thread_id) {
            let this = self.clone();
            work.push(rt::spawn(async move { this.requester_closed(&id).await }));
        }
        work.extend(self.open_ids(|sub| &sub.to_thread_id).iter().map(|id| self.evaluate(id)));
        settled(work).await;
    }

    /// Written in order, the latest state each time; unreadable entries and unknown top-level keys go back as they came. Resolves false when
    /// the write failed (or the outbox is read-only this run).
    fn persist(self: &Rc<Self>) -> Promise<bool> {
        if self.read_only.borrow().is_some() {
            return Promise::resolved(false);
        }
        prune(&self.subs, |sub| sub.state == ReplySubscriptionState::Done);
        prune(&self.outbox_deliveries, |delivery| !undelivered(delivery.state));
        prune(&self.notices, |notice| !undelivered(notice.state));
        self.subs.borrow().iter().for_each(|sub| sub.borrow().note_keys());
        self.outbox_deliveries.borrow().iter().for_each(|delivery| delivery.borrow().note_keys());
        let snapshot = serialize_reply_outbox(&ReplyOutbox {
            subscriptions: self.subs.borrow().iter().map(copy).collect(),
            deliveries: self.outbox_deliveries.borrow().iter().map(copy).collect(),
            attention_notices: Some(self.notices.borrow().iter().map(copy).collect()),
            ..self.outbox_rest.borrow().clone()
        });
        let before = self.writes.borrow().clone();
        self.pending_writes.set(self.pending_writes.get() + 1);
        let this = self.clone();
        let attempt = rt::spawn(async move {
            before.await;
            match atomic_write_file(&this.opts.outbox_file, &snapshot, None).await {
                Ok(()) => true,
                Err(error) => {
                    this.warn(&format!("[replies] could not write the reply outbox {error:?}"));
                    false
                }
            }
        });
        let (this, written) = (self.clone(), attempt.clone());
        self.writes.replace(rt::spawn(async move {
            written.await;
            this.pending_writes.set(this.pending_writes.get() - 1);
        }));
        attempt
    }
}

#[async_trait(?Send)]
impl DeliveryListener for ReplyRouter {
    /// Bound by the delivery queue's own `attach_api`: listen on the bus, then reconcile.
    fn attach_api(&self, api: Rc<dyn DaemonApi>) {
        let Some(this) = self.me.upgrade() else { return };
        self.api.replace(Some(api.clone()));
        if let Some(before) = self.unsubscribe.take() {
            before.off();
        }
        let weak = self.me.clone();
        let subscription = api.subscribe(Rc::new(move |event| {
            if let Some(this) = weak.upgrade().filter(|_| event.channel == "sessions") {
                this.heard(&event.r#type, &event.payload);
            }
            Ok(())
        }));
        self.unsubscribe.replace(Some(subscription));
        let router = this.clone();
        let ready = this.track(async move {
            if let Err(error) = router.reconcile().await {
                router.warn(&format!("[replies] the boot reconciliation failed {error:?}"));
            }
            Ok(())
        });
        self.ready.replace(Some(ready));
        this.arm_recheck();
    }

    /// A queued entry's turn landed: bind a message's subscription, or mark a reply delivered.
    async fn posted(&self, entry: &MergeOutboxEntry, command_id: &str, seq: i64) -> rt::Result<()> {
        let Some(this) = self.me.upgrade() else { return Ok(()) };
        if entry.kind == Some(MergeOutboxEntryKind::Reply) {
            if let Some(notice) = this.notice_of(&entry.merge_id) {
                let fresh = notice.borrow().state != ReplyDeliveryState::Delivered;
                if fresh {
                    this.settle_notice(&notice, ReplyDeliveryState::Delivered);
                    this.persist().await;
                }
                return Ok(());
            }
            let delivery = this.delivery_entry(&entry.merge_id).filter(|delivery| delivery.borrow().state != ReplyDeliveryState::Delivered);
            if let Some(delivery) = delivery {
                {
                    let mut delivery = delivery.borrow_mut();
                    delivery.state = ReplyDeliveryState::Delivered;
                    delivery.delivered_at = Some(this.stamp());
                }
                this.persist().await;
            }
            return Ok(());
        }
        let Some(sub) = this.message_sub(entry).filter(|sub| sub.borrow().posted.is_none()) else { return Ok(()) };
        let binding = this.binding_of(&entry.parent_session_id, command_id, seq).await;
        {
            let mut extra = Map::new();
            set(&mut extra, "at", this.stamp());
            // The host stores the text trimmed (`parse_turn_input`): hashed as it will be read back.
            set(&mut extra, "inputHash", hash_text(str16::trim(&entry.input)));
            let mut sub = sub.borrow_mut();
            sub.posted = Some(ReplyPostedRecord {
                command_id: command_id.to_owned(),
                seq,
                message_id: binding.message_id,
                steer_message_id: binding.steer_message_id,
                extra,
                key_order: Default::default(),
            });
            if binding.turn_id.is_some() {
                sub.turn_id = binding.turn_id;
            }
            sub.updated_at = Some(this.stamp());
        }
        this.persist().await;
        this.evaluate(&entry.parent_session_id).detach();
        Ok(())
    }

    /// A pending entry was discarded (Deliver now / Discard): a reply dropped, or a message that never ran.
    async fn discarded(&self, entry: &MergeOutboxEntry, by_session_id: &str) -> rt::Result<()> {
        let Some(this) = self.me.upgrade() else { return Ok(()) };
        if entry.kind == Some(MergeOutboxEntryKind::Reply) {
            if let Some(notice) = this.notice_of(&entry.merge_id) {
                let open = undelivered(notice.borrow().state);
                if open {
                    this.settle_notice(&notice, ReplyDeliveryState::Dropped);
                    this.persist().await;
                }
                return Ok(());
            }
            if let Some(delivery) = this.delivery_entry(&entry.merge_id).filter(|delivery| undelivered(delivery.borrow().state)) {
                delivery.borrow_mut().state = ReplyDeliveryState::Dropped;
                this.persist().await;
            }
            return Ok(());
        }
        let Some(shared) = this.message_sub(entry).filter(|sub| unclaimed(sub.borrow().state)) else { return Ok(()) };
        let sub = copy(&shared);
        if by_session_id == sub.from_thread_id {
            // The requester took its own message back: nothing to tell it, a waiter hears it at once.
            let waiter = this.waiter_of(&sub.id);
            this.finish(&shared, ReplySubscriptionEnding::Discarded);
            this.persist().await;
            if let Some(waiter) = waiter {
                let text = "You discarded the message before it ran, so no reply will come.".to_owned();
                this.resolve_wait(&waiter, &ReplyResult::Notice { text });
            }
            return Ok(());
        }
        // The claim is recorded before the queue lets the entry go; its delivery follows outside the target's lane (it goes into the
        // requester's).
        let text = this.notice_text(NoticeText::Discarded, &sub);
        let delivery = this.claim(&shared, &ReplyResult::Notice { text }).await;
        let router = this.clone();
        this.track(async move {
            router.deliver(delivery).await;
            Ok(())
        });
        Ok(())
    }

    async fn stop(&self) -> rt::Result<()> {
        self.stopped.set(true);
        if let Some(unsubscribe) = self.unsubscribe.take() {
            unsubscribe.off();
        }
        if let Some(recheck) = self.recheck.take() {
            recheck.clear();
        }
        let writes = self.writes.borrow().clone();
        writes.await;
        Ok(())
    }

    /// Right before the queue posts a `reply` entry on its own, the record decides: held after a stop (kept for the user), dropped after a
    /// stop (taken off the queue), or deferred while a stop of its receiver is on its way to the host.
    fn post_veto(&self, entry: &MergeOutboxEntry) -> Option<PostVeto> {
        if entry.kind != Some(MergeOutboxEntryKind::Reply) {
            return None;
        }
        if let Some(delivery) = self.delivery_entry(&entry.merge_id) {
            let delivery = delivery.borrow();
            if flag(&delivery.extra, "held") {
                return Some(PostVeto::Hold { reason: HELD_AFTER_STOP_TEXT.to_owned() });
            }
            if delivery.state == ReplyDeliveryState::Dropped {
                return Some(PostVeto::Drop);
            }
        }
        if self.notice_of(&entry.merge_id).is_some_and(|notice| notice.borrow().state == ReplyDeliveryState::Dropped) {
            return Some(PostVeto::Drop);
        }
        self.stopping.borrow().contains_key(&entry.parent_session_id).then_some(PostVeto::Defer)
    }
}

impl ReplyRouter {
    /// The attention notice a queue entry carries.
    fn notice_of(&self, merge_id: &str) -> Option<Notice> {
        self.notices.borrow().iter().find(|notice| notice.borrow().command_id == merge_id).cloned()
    }

    /// The delivery a queue entry carries.
    fn delivery_entry(&self, merge_id: &str) -> Option<Delivery> {
        self.outbox_deliveries.borrow().iter().find(|delivery| delivery_entry_id(&delivery.borrow()) == merge_id).cloned()
    }

    /// The subscription a queued message belongs to; `None` for any other entry.
    fn message_sub(&self, entry: &MergeOutboxEntry) -> Option<Sub> {
        let id = entry.subscription_id.as_ref().filter(|_| entry.kind == Some(MergeOutboxEntryKind::Message))?;
        self.find_sub(|sub| sub.id == *id)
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
    /// - a subscription whose reply a waiter took is marked `stopHold` too: the stopped call may never hand it to the provider, and its
    ///   release then re-delivers it under the same rule;
    /// - a delivery already waiting for the stopped chat is not posted: a notice (an interrupted, failed or closed turn) is dropped, a real
    ///   reply is held for the user (Deliver now / Discard);
    /// - an attention notice waiting for it is dropped.
    ///
    /// The children's own transcripts keep everything (`read_transcript`).
    async fn delegates_stopped(&self, links: &[StoppedDelegateLink]) -> rt::Result<()> {
        let Some(this) = self.me.upgrade().filter(|_| !links.is_empty()) else { return Ok(()) };
        let linked = |from: &str, to: &str| links.iter().any(|link| link.parent_id == from && link.child_id == to);
        // One synchronous step: every mark lands before anything can post.
        let mut waiters: Vec<Rc<Waiter>> = Vec::new();
        let mut unposted: Vec<String> = Vec::new();
        let mut settling: IndexSet<String> = IndexSet::new();
        for shared in this.all_subs() {
            let sub = copy(&shared);
            if !linked(&sub.from_thread_id, &sub.to_thread_id) {
                continue;
            }
            if sub.state == ReplySubscriptionState::ClaimedByWaiter || handed_to_waiter(&sub) {
                // The stop may end the call that took the reply: released afterwards, it is held.
                set(&mut shared.borrow_mut().extra, "stopHold", true);
                continue;
            }
            if !unclaimed(sub.state) {
                continue;
            }
            waiters.extend(this.waiter_of(&sub.id).filter(|waiter| waiter.live.get()));
            if sub.posted.is_none() {
                // Never ran: taken back, and nothing will come of it.
                unposted.push(sub_entry_id(&sub).to_owned());
                this.finish(&shared, ReplySubscriptionEnding::Stopped);
                continue;
            }
            {
                let mut record = shared.borrow_mut();
                set(&mut record.extra, "stopHold", true);
                record.updated_at = Some(this.stamp());
            }
            settling.insert(sub.to_thread_id);
        }
        let mut queued_held: Vec<String> = Vec::new();
        let mut queued_dropped: Vec<String> = Vec::new();
        for delivery in this.all_deliveries() {
            let mut delivery = delivery.borrow_mut();
            if !undelivered(delivery.state) || flag(&delivery.extra, "held") || !linked(&delivery.to_thread_id, &delivery.from_thread_id) {
                continue;
            }
            let queued = (delivery.state == ReplyDeliveryState::Queued).then(|| delivery_entry_id(&delivery));
            if carries_reply(delivery.outcome) {
                set(&mut delivery.extra, "held", true);
                queued_held.extend(queued);
            } else {
                queued_dropped.extend(queued);
                delivery.state = ReplyDeliveryState::Dropped;
                set(&mut delivery.extra, "stopped", true);
            }
        }
        for shared in this.all_notices() {
            let notice = copy(&shared);
            if !undelivered(notice.state) || !linked(&notice.to_thread_id, &notice.from_thread_id) {
                continue;
            }
            if notice.state == ReplyDeliveryState::Queued {
                queued_dropped.push(notice.command_id);
            }
            this.settle_notice(&shared, ReplyDeliveryState::Dropped);
        }
        // Then the effects.
        this.persist().await;
        for waiter in waiters {
            let text = this.notice_text(NoticeText::StopWait, &copy(&waiter.sub));
            this.resolve_wait(&waiter, &ReplyResult::Notice { text });
        }
        let queue = &this.opts.queue;
        for entry_id in unposted {
            queue.clone().drop_entry(&entry_id).await;
        }
        for entry_id in queued_held {
            queue.clone().hold(&entry_id, HELD_AFTER_STOP_TEXT).await;
        }
        for entry_id in queued_dropped {
            queue.clone().drop_entry(&entry_id).await;
        }
        // A child that finished before the stop: its reply is claimed (and held) now, not lost.
        for child_id in settling {
            this.evaluate(&child_id).detach();
        }
        Ok(())
    }

    /// A stop of `session_id` is on its way to the host (the command route, before it forwards): until `stop_resolved`, no reply is posted to
    /// it on the queue's own, so a turn the stop settles cannot be woken in the moment before the stop's own marks land.
    fn stop_requested(&self, session_id: &str) {
        *self.stopping.borrow_mut().entry(session_id.to_owned()).or_default() += 1;
    }

    /// The host answered that stop (its marks, when it took it, already made): replies may flow again.
    fn stop_resolved(&self, session_id: &str) {
        {
            let mut stopping = self.stopping.borrow_mut();
            if let Some(left) = stopping.get_mut(session_id).filter(|left| **left > 1) {
                *left -= 1;
                return;
            }
            stopping.shift_remove(session_id);
        }
        self.opts.queue.clone().kick(session_id);
    }
}

// Reads of the target. A thread is read as it came: a field or a row this build cannot read must not lose a reply.

/// What a look at a bound turn found. `read` is false when nothing was read (no API yet, or the history lookup is backing off): such a miss
/// is no failed read.
struct ReadResult {
    result: Option<ReplyResult>,
    read: bool,
}

/// What the history below the window says of a bound turn.
enum Outside {
    /// With its result once it settled: the index records completion, not the end state, so a settled one reads `completed`.
    Found(Option<ReplyResult>),
    /// The thread holds no such turn: no older history, or every page read.
    Absent,
    /// No usable index, or not reached; `deferred` when no lookup ran because an earlier inconclusive one is backing off.
    Unknown { deferred: bool },
}

/// What the target's HEAD alone says of some bound turns.
enum Ahead {
    /// The head could not be read (a snapshot read failing the same way).
    Unreadable,
    /// Any of them settled, is not in the window, or can only be found by its text: then the whole snapshot decides.
    Undecided,
    /// Each one's turn (its id), still unsettled, and whether the target asks its user something.
    Running { asking: bool, turns: Vec<(Sub, Option<String>)> },
}

/// What a posted command opened or steered.
#[derive(Default)]
struct Binding {
    message_id: Option<String>,
    turn_id: Option<String>,
    steer_message_id: Option<String>,
}

/// What the router reads of a turn.
struct TurnView {
    turn_id: Option<String>,
    /// `None`: a state this build does not know.
    state: Option<TurnState>,
    user_message_id: Option<String>,
    requested_at: Option<String>,
    error_message: Option<String>,
    caused_by: Option<CausedBy>,
}
impl TurnView {
    fn read(turn: &Value) -> Self {
        let text = |key: &str| json::get_str(turn, &[key]).map(str::to_owned);
        Self {
            turn_id: text("turnId"),
            state: json::get_str(turn, &["state"]).and_then(TurnState::from_name),
            user_message_id: text("userMessageId"),
            requested_at: text("requestedAt"),
            error_message: text("errorMessage"),
            caused_by: turn.get("causedBy").and_then(|caused_by| json::from_ref(caused_by).ok()),
        }
    }

    fn is_settled(&self) -> bool {
        self.state.is_some_and(TurnState::is_settled)
    }
}

/// What the router reads of a snapshot.
struct ThreadView {
    turns: Vec<TurnView>,
    items: Vec<Value>,
    history: Option<Value>,
    last_error: Option<String>,
}
impl ThreadView {
    fn read(mut thread: Value) -> rt::Result<Self> {
        let Some(Value::Array(items)) = thread.get_mut("items").map(Value::take) else { return Err(undefined_read("find")) };
        let turns = json::get_array(&thread, &["turns"]).ok_or_else(|| undefined_read("find"))?;
        Ok(Self {
            turns: turns.iter().map(TurnView::read).collect(),
            items,
            history: thread.get("history").filter(|bounds| json::truthy(bounds)).cloned(),
            last_error: json::get_str(&thread, &["head", "session", "lastError"]).map(str::to_owned),
        })
    }
}

/// What reading `key` of a missing part of an answer throws.
fn undefined_read(key: &str) -> rt::Error {
    rt::Error::type_error(format!("Cannot read properties of undefined (reading '{key}')"))
}

/// Whether a head or a snapshot has an open approval or question.
fn asks_user(thread: &Value) -> rt::Result<bool> {
    let pending = json::get_object(thread, &["pending"]).ok_or_else(|| undefined_read("approvals"))?;
    let some = |key: &str| {
        let list = pending.get(key).and_then(Value::as_array);
        list.map(|list| !list.is_empty()).ok_or_else(|| undefined_read("length"))
    };
    Ok(some("approvals")? || some("userInputs")?)
}

/// The history pages below the window, read for one bound turn (see [`ReplyRouter::look_outside_window`]).
async fn read_history_for(api: &dyn DaemonApi, sub: &ReplySubscriptionRecord, first_cursor: Value) -> rt::Result<Outside> {
    let unknown = Ok(Outside::Unknown { deferred: false });
    let message_id = sub.posted.as_ref().and_then(|posted| posted.message_id.as_deref());
    let mut cursor = first_cursor;
    for _ in 0..HISTORY_PAGES {
        if cursor.is_null() {
            break;
        }
        let query = IndexMap::from([
            ("before".to_owned(), json::string(&cursor)),
            ("turns".to_owned(), THREAD_HISTORY_MAX_TURNS.to_string()),
        ]);
        let opts = DaemonRequestOptions { query: Some(query), ..Default::default() };
        let res = match api.request(DaemonMethod::Get, &agent_chat_routes::history(&sub.to_thread_id), opts).await {
            Ok(res) if res.status < 400 => res,
            _ => return unknown,
        };
        let turns = json::get_array(&res.body, &["turns"]).ok_or_else(|| undefined_read("find"))?;
        let found = turns.iter().find(|turn| {
            let is = |key: &str, id: Option<&str>| id.is_some() && json::get_str(turn, &[key]) == id;
            is("turnId", sub.turn_id.as_deref()) || is("userMessageId", message_id)
        });
        if let Some(turn) = found {
            if turn.get("completedAt") == Some(&Value::Null) {
                return Ok(Outside::Found(None));
            }
            let turn_id = json::get_str(turn, &["turnId"]).unwrap_or_default();
            let items = json::get_array(&res.body, &["items"]).ok_or_else(|| undefined_read("filter"))?;
            return Ok(Outside::Found(Some(ReplyResult::Turn {
                turn_id: Some(turn_id.to_owned()),
                state: ReplyWaitTurnState::Completed,
                reply: reply_text(items, turn_id, steer_of(sub)),
                error: None,
            })));
        }
        let page = json::get_object(&res.body, &["page"]).ok_or_else(|| undefined_read("beforeCursor"))?;
        let Some(next) = page.get("beforeCursor") else { return unknown };
        cursor = next.clone();
    }
    if cursor.is_null() { Ok(Outside::Absent) } else { unknown }
}

/// What the target's HEAD alone says of `subs`' bound turns: each one's turn, found by its turn id or its message (the first two of
/// [`ReplyRouter::bound_turn`]'s rules, over the whole window through the head's `matchedTurns`).
async fn running_bound_turns(api: &dyn DaemonApi, target_id: &str, subs: &[Sub]) -> rt::Result<Ahead> {
    let bound: Vec<(Option<String>, Option<String>)> = subs
        .iter()
        .map(|sub| {
            let sub = sub.borrow();
            (sub.turn_id.clone(), sub.posted.as_ref().and_then(|posted| posted.message_id.clone()))
        })
        .collect();
    if bound.iter().any(|(turn_id, message_id)| turn_id.is_none() && message_id.is_none()) {
        return Ok(Ahead::Undecided);
    }
    let turn_ids: IndexSet<String> = bound.iter().filter_map(|(turn_id, _)| turn_id.clone()).collect();
    let message_ids: IndexSet<String> = bound.iter().filter_map(|(_, message_id)| message_id.clone()).collect();
    if turn_ids.len() > THREAD_HEAD_LOOKUP_MAX || message_ids.len() > THREAD_HEAD_LOOKUP_MAX {
        return Ok(Ahead::Undecided);
    }
    let query = ThreadHeadQuery {
        reply_chars: None,
        turn_ids: Some(turn_ids.into_iter().collect()),
        message_ids: Some(message_ids.into_iter().collect()),
    };
    let Ok(head) = read_thread_head(api, target_id, &query).await else { return Ok(Ahead::Unreadable) };
    let Some(matched) = json::get_array(&head, &["matchedTurns"]) else { return Ok(Ahead::Undecided) };
    let matched: Vec<TurnView> = matched.iter().map(TurnView::read).collect();
    let mut turns = Vec::with_capacity(subs.len());
    for (sub, (turn_id, message_id)) in subs.iter().zip(&bound) {
        let by_id = turn_id.as_ref().and_then(|id| matched.iter().find(|turn| turn.turn_id.as_ref() == Some(id)));
        let by_message = || message_id.as_ref().and_then(|id| matched.iter().find(|turn| turn.user_message_id.as_ref() == Some(id)));
        match by_id.or_else(by_message) {
            Some(turn) if !turn.is_settled() => turns.push((sub.clone(), turn.turn_id.clone())),
            _ => return Ok(Ahead::Undecided),
        }
    }
    Ok(Ahead::Running { asking: asks_user(&head)?, turns })
}

/// An open request of a delegated child.
struct OpenRequest {
    request_id: String,
    kind: DelegateAttentionKind,
    quote: String,
}

/// The child's open requests, in the ids `agentChat.pending` announces them under: the host's questions and approvals (its head), the
/// daemon's secret cards and Orquester approval cards; and the exchange of its latest turn. A list that cannot be read contributes nothing
/// this pass.
async fn open_requests_of(api: &dyn DaemonApi, child_id: &str) -> (Vec<OpenRequest>, Option<CausedBy>) {
    let mut requests = Vec::new();
    let mut running = None;
    let text = |value: &Value, key: &str| json::get_str(value, &[key]).unwrap_or_default().to_owned();
    // The head could not be read: the next pass looks again.
    if let Ok(head) = read_thread_head(api, child_id, &ThreadHeadQuery::default()).await {
        let list = |key: &str| json::get_array(&head, &["pending", key]).map(Vec::as_slice).unwrap_or_default();
        for question in list("userInputs") {
            let asked = json::get_array(question, &["questions"]).map(Vec::as_slice).unwrap_or_default();
            let quotes: Vec<&str> =
                asked.iter().filter_map(|entry| json::get_str(entry, &["question"])).map(str16::trim).filter(|quote| !quote.is_empty()).collect();
            requests.push(OpenRequest {
                request_id: text(question, "requestId"),
                kind: DelegateAttentionKind::Question,
                quote: quotes.join(" / "),
            });
        }
        for approval in list("approvals") {
            let detail = json::get_str(approval, &["detail"]).map(str16::trim).filter(|detail| !detail.is_empty());
            requests.push(OpenRequest {
                request_id: text(approval, "requestId"),
                kind: DelegateAttentionKind::Approval,
                quote: detail.map_or_else(|| text(approval, "requestKind"), str::to_owned),
            });
        }
        running = json::get_array(&head, &["recentTurns"]).and_then(|turns| turns.last()).and_then(|turn| TurnView::read(turn).caused_by);
    }
    for secret in cards(api, &agent_chat_routes::secret_requests(child_id), "requests").await {
        requests.push(OpenRequest {
            request_id: secret_pending_request_id(&text(&secret, "requestId")),
            kind: DelegateAttentionKind::Secret,
            quote: text(&secret, "name"),
        });
    }
    for card in cards(api, &agent_chat_routes::tool_approvals(child_id), "approvals").await {
        requests.push(OpenRequest {
            request_id: approval_pending_request_id(&text(&card, "approvalId")),
            kind: DelegateAttentionKind::Approval,
            quote: text(&card, "title"),
        });
    }
    (requests, running)
}

/// The list `key` of a daemon route's answer; empty when it cannot be read.
async fn cards(api: &dyn DaemonApi, path: &str, key: &str) -> Vec<Value> {
    match api.request(DaemonMethod::Get, path, DaemonRequestOptions::default()).await {
        Ok(res) if res.status < 400 => json::get_array(&res.body, &[key]).cloned().unwrap_or_default(),
        _ => Vec::new(),
    }
}

/// The thread's head (`thread_head_of`), with the turns `query` looks up.
async fn read_thread_head(api: &dyn DaemonApi, session_id: &str, query: &ThreadHeadQuery) -> rt::Result<Value> {
    let params = thread_head_query_params(query);
    let opts = DaemonRequestOptions { query: (!params.is_empty()).then_some(params), ..Default::default() };
    let res = api.request(DaemonMethod::Get, &agent_chat_routes::thread_head(session_id), opts).await?;
    if res.status >= 400 || !json::truthy_opt(json::get(&res.body, &["head"])) {
        return Err(rt::Error::new("thread head unreadable"));
    }
    Ok(res.body)
}

async fn read_thread(api: &dyn DaemonApi, session_id: &str) -> rt::Result<Value> {
    let mut res = api.request(DaemonMethod::Get, &agent_chat_routes::thread(session_id), DaemonRequestOptions::default()).await?;
    if res.status >= 400 || json::get_str(&res.body, &["kind"]) != Some("snapshot") {
        return Err(rt::Error::new("thread unreadable"));
    }
    Ok(res.body.get_mut("thread").map(Value::take).unwrap_or_default())
}

// Pure helpers

fn share<T>(record: T) -> Shared<T> {
    Rc::new(RefCell::new(record))
}
/// The record as it is now, for what must not hold it borrowed.
fn copy<T: Clone>(record: &Shared<T>) -> T {
    record.borrow().clone()
}

// The passthrough fields of a record.
fn flag(extra: &Map<String, Value>, key: &str) -> bool {
    json::truthy_opt(extra.get(key))
}
fn count(extra: &Map<String, Value>, key: &str) -> Option<i64> {
    extra.get(key).and_then(json::int)
}
fn text_of(extra: &Map<String, Value>, key: &str) -> Option<String> {
    extra.get(key).and_then(Value::as_str).map(str::to_owned)
}
fn set(extra: &mut Map<String, Value>, key: &str, value: impl Into<Value>) {
    extra.insert(key.to_owned(), value.into());
}

/// `waiting` or `notify`.
fn unclaimed(state: ReplySubscriptionState) -> bool {
    matches!(state, ReplySubscriptionState::Waiting | ReplySubscriptionState::Notify)
}
/// `pending` or `queued`.
fn undelivered(state: ReplyDeliveryState) -> bool {
    matches!(state, ReplyDeliveryState::Pending | ReplyDeliveryState::Queued)
}
fn ended(sub: &ReplySubscriptionRecord, ending: ReplySubscriptionEnding) -> bool {
    sub.ended.as_deref() == Some(ending.as_str())
}
/// `done`: a waiter took the reply.
fn handed_to_waiter(sub: &ReplySubscriptionRecord) -> bool {
    sub.state == ReplySubscriptionState::Done && ended(sub, ReplySubscriptionEnding::Waiter)
}
/// Ended before its message ran, and its chat was sent nothing about it.
fn ended_unsent(sub: &ReplySubscriptionRecord) -> bool {
    let told = ended(sub, ReplySubscriptionEnding::Delivered) || ended(sub, ReplySubscriptionEnding::Closed);
    sub.state == ReplySubscriptionState::Done && sub.posted.is_none() && sub.ended.is_some() && !told
}
/// A completed turn's reply: held after a stop of the requester, where any other end stays unsaid.
fn completed(result: &ReplyResult) -> bool {
    matches!(result, ReplyResult::Turn { state: ReplyWaitTurnState::Completed, .. })
}
/// Delivery outcomes that carry the child's reply: held after a stop. The rest are notices: dropped.
fn carries_reply(outcome: ReplyDeliveryOutcome) -> bool {
    matches!(outcome, ReplyDeliveryOutcome::Reply | ReplyDeliveryOutcome::Empty | ReplyDeliveryOutcome::ExchangeLimit)
}
/// Where a delivery stands once the queue took it.
fn handed_state(outcome: EnqueueOutcome) -> ReplyDeliveryState {
    match outcome {
        EnqueueOutcome::Sent { .. } => ReplyDeliveryState::Delivered,
        EnqueueOutcome::Queued => ReplyDeliveryState::Queued,
    }
}
/// The queue entry of the subscription's message.
fn sub_entry_id(sub: &ReplySubscriptionRecord) -> &str {
    sub.queue_entry_id.as_deref().unwrap_or(&sub.command_id)
}
fn delivery_entry_id(delivery: &ReplyDeliveryRecord) -> String {
    delivery.queue_entry_id.clone().unwrap_or_else(|| delivery.id.clone())
}
fn steer_of(sub: &ReplySubscriptionRecord) -> Option<&str> {
    sub.posted.as_ref().and_then(|posted| posted.steer_message_id.as_deref())
}
/// Record the turn a subscription is bound to; true when that is news.
fn bind_turn(sub: &Sub, turn_id: Option<&str>) -> bool {
    let mut sub = sub.borrow_mut();
    let moved = turn_id.is_some() && sub.turn_id.as_deref() != turn_id;
    if moved {
        sub.turn_id = turn_id.map(str::to_owned);
    }
    moved
}
fn delegated_by(child: &SessionSummary, parent_id: &str) -> bool {
    child.lineage.as_ref().is_some_and(|lineage| lineage.relation == ThreadLineageRelation::Delegate && lineage.parent_thread_id == parent_id)
}
/// An agent acting for another chat than its own.
fn acts_as_another(principal: Option<&CallerPrincipal>, thread_id: &str) -> bool {
    principal.and_then(CallerPrincipal::as_agent).is_some_and(|agent| agent.thread_id != thread_id)
}
/// A turn mode as a queue entry carries it: only plan is said.
fn plan_only(mode: InteractionModeRecord) -> Option<InteractionModeRecord> {
    Some(mode).filter(|mode| *mode == InteractionModeRecord::Plan)
}
fn caused_by_record(caused_by: CausedBy) -> CausedByRecord {
    CausedByRecord { thread_id: caused_by.thread_id, exchange_id: caused_by.exchange_id, hop: caused_by.hop }
}

async fn settled(steps: Vec<Promise<()>>) {
    for step in steps {
        step.await;
    }
}

/// `finished` records beyond [`DONE_MEMORY`] leave the file, oldest first; open ones never do.
fn prune<T>(records: &RefCell<Vec<Shared<T>>>, finished: impl Fn(&T) -> bool) {
    let mut records = records.borrow_mut();
    let mut over = records.iter().filter(|record| finished(&record.borrow())).count().saturating_sub(DONE_MEMORY);
    records.retain(|record| {
        let dropped = over > 0 && finished(&record.borrow());
        over -= usize::from(dropped);
        !dropped
    });
}

/// A short, stable hash of a message text (the binding fallback compares texts by it).
fn hash_text(text: &str) -> String {
    let mut hash = crypto::sha256_hex(text);
    hash.truncate(32);
    hash
}

/// A context chip as the queue entry stores it.
fn queue_chip(chip: ComposerContextRecord) -> MergeOutboxContextRecord {
    MergeOutboxContextRecord { kind: chip.kind, label: chip.label, r#ref: chip.r#ref, extra: Map::new() }
}
/// A chip of the request, its unknown fields kept. One without a kind and a label is refused here in the words the host would refuse the
/// whole message with; a `ref` that is no string is left out, as the host does.
fn given_chip(index: usize, chip: &Value) -> rt::Result<MergeOutboxContextRecord> {
    let mut chip = chip.clone();
    if let Some(chip) = chip.as_object_mut().filter(|chip| !chip.get("ref").is_some_and(Value::is_string)) {
        chip.shift_remove("ref");
    }
    json::from_value(chip)
        .map_err(|_| ReplyError::new(format!("context[{index}] must carry a kind and a label."), ReplyErrorCode::InvalidCommand).into())
}

/// A message of Orquester's to a chat, from the chat `session_id`.
fn message_from(origin: ThreadMessageOrigin, title: &str, session_id: &str, project_path: &str, text: &str) -> String {
    let project = (!project_path.is_empty()).then(|| project_label(project_path));
    build_thread_message(BuildThreadMessageInput {
        from_session_id: Some(session_id),
        from_project: project.as_deref(),
        ..BuildThreadMessageInput::new(origin, title, text)
    })
}

fn one_line(text: &str) -> String {
    str16::trim(&rt::re!(r"\s+", "g").replace(text, " ")).to_owned()
}

/// `workspace/project` of a project path, as a header names it.
pub fn project_label(project_path: &str) -> String {
    let project = path::basename(project_path);
    let workspace = path::basename(&path::dirname(project_path));
    if workspace.is_empty() || workspace == project { project.to_string() } else { format!("{workspace}/{project}") }
}

/// A reply that fits a turn, cut with a pointer to the rest.
fn cut_reply(reply: &str, session_id: &str) -> String {
    if str16::len(reply) <= REPLY_DELIVERY_MAX_TEXT_CHARS {
        return reply.to_owned();
    }
    let start = str16::slice(reply, 0, REPLY_DELIVERY_MAX_TEXT_CHARS as i64);
    format!("{start}\n\n[… cut here: read the whole reply with read_transcript {{sessionId: \"{session_id}\"}}.]")
}

/// Never forward text that preceded a steer, even if its message has fallen out of the window.
fn reply_text(items: &[Value], turn_id: &str, steer_message_id: Option<&str>) -> String {
    let after = match steer_message_id {
        None => items,
        Some(id) => match items.iter().position(|item| json::get_str(item, &["id"]) == Some(id)) {
            Some(index) => &items[index + 1..],
            None => return String::new(),
        },
    };
    // A row this build cannot read, of any other turn or kind, must not lose the reply.
    let of_turn = |item: &&Value| json::get_str(item, &["kind"]) == Some("message") && json::get_str(item, &["turnId"]) == Some(turn_id);
    let messages: Vec<ThreadItem> = after.iter().filter(of_turn).filter_map(|item| json::from_ref(item).ok()).collect();
    str16::trim(&assistant_text_for_turn(&messages, turn_id, None)).to_owned()
}

/// A settled bound turn's result. With `steer_message_id`, only the assistant text after that message is the reply.
fn turn_result(items: &[Value], last_error: Option<&str>, turn: &TurnView, steer_message_id: Option<&str>) -> ReplyResult {
    let state = match turn.state {
        Some(TurnState::Completed) => ReplyWaitTurnState::Completed,
        Some(TurnState::Failed) => ReplyWaitTurnState::Failed,
        _ => ReplyWaitTurnState::Interrupted,
    };
    let error = turn.error_message.as_deref().or_else(|| last_error.filter(|_| state == ReplyWaitTurnState::Failed));
    ReplyResult::Turn {
        turn_id: turn.turn_id.clone(),
        state,
        reply: turn.turn_id.as_deref().map(|turn_id| reply_text(items, turn_id, steer_message_id)).unwrap_or_default(),
        error: json::non_empty(error).map(str::to_owned),
    }
}

/// Why no reply will come, or not as a message.
#[derive(Clone, Copy)]
enum NoticeText {
    Discarded,
    Lost,
    Expired,
    Stopped,
    StopWait,
    StopHeld,
}

// What a wait or a release answers

fn notify_answer(reason: ReplyWaitNotifyReason) -> ReplyWaitResponse {
    ReplyWaitResponse::Notify { reason, will_notify: true }
}
/// No reply, and why.
fn unanswered(turn_id: Option<String>, state: ReplyWaitTurnState, error: impl Into<String>) -> ReplyWaitResponse {
    ReplyWaitResponse::Replied { turn_id, state, reply: None, empty_reply: false, error: Some(error.into()) }
}
fn failed_answer(turn_id: Option<String>, error: impl Into<String>) -> ReplyWaitResponse {
    unanswered(turn_id, ReplyWaitTurnState::Failed, error)
}

/// What a waiter answers for a result (an empty reply is `emptyReply`, no `reply`).
fn wait_response_of(result: &ReplyResult) -> ReplyWaitResponse {
    match result {
        // It replied, then closed: never `closed` (read as "closed before replying"); a failed answer with the reason, which every reader of
        // this response already shows.
        ReplyResult::Closed { after_reply: true } => failed_answer(
            None,
            "That chat replied, then was closed before its reply could be handed out again; the reply can no longer be read.",
        ),
        ReplyResult::Closed { after_reply: false } => ReplyWaitResponse::Closed,
        ReplyResult::Notice { text } => failed_answer(None, text.as_str()),
        ReplyResult::Turn { turn_id, state, reply, error, .. } => ReplyWaitResponse::Replied {
            turn_id: turn_id.clone(),
            state: *state,
            reply: (!reply.is_empty()).then(|| reply.clone()),
            empty_reply: reply.is_empty() && *state == ReplyWaitTurnState::Completed,
            error: json::non_empty(error.as_deref()).map(str::to_owned),
        },
    }
}

fn release_answer(released: bool, sub: &Sub) -> ReplySubscriptionReleaseResponse {
    ReplySubscriptionReleaseResponse { released, state: sub.borrow().state.as_str().to_owned() }
}

/// The answer a repeat of a subscription's request gets.
fn response_of(sub: ReplySubscriptionRecord) -> ReplySubscriptionResponse {
    match sub.posted {
        Some(posted) => ReplySubscriptionResponse {
            subscription_id: sub.id,
            command_id: sub.command_id,
            queue_entry_id: None,
            delivery: ReplySubscriptionDelivery::Sent,
            seq: Some(posted.seq),
        },
        None => ReplySubscriptionResponse {
            subscription_id: sub.id,
            queue_entry_id: Some(sub.queue_entry_id.unwrap_or_else(|| sub.command_id.clone())),
            command_id: sub.command_id,
            delivery: ReplySubscriptionDelivery::Queued,
            seq: None,
        },
    }
}
