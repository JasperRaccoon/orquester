//! Port of apps/daemon/src/push.ts
use async_trait::async_trait;
use fastify::Fastify;
use indexmap::IndexMap;
use orq_api_5::api_pkg::{PushInfoResponse, PushNotificationEvent, PushNotifyRequest, PushSubscribeRequest, SessionSummary};
use orq_api_agent_chat_13::api_pkg::agent_chat::CallerPrincipal;
use orq_config_3::config_pkg::PushConfig;
use orq_workflows_1::workflows::notifier::{WorkflowGatePushPayload, WorkflowPushPayload, WorkflowPushSender};
use rt::console::{Logger, console};
use rt::{Promise, Result};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// VAPID `sub` claim: a contact URI, per the Web Push spec.
const VAPID_SUBJECT: &str = "mailto:orquester@example.com";

/// Minimum gap between attention pushes for the SAME session (avoids bell spam).
const DEBOUNCE_MS: i64 = 30_000;

rt::string_enum! {
    /// Which structural push [`PushService::notify_structural`] sends. `plan-ready` is its own kind, not a `needs-input` with different
    /// copy: a finished turn that left a plan on the table is neither blocked on an answer nor finished with the work.
    pub enum StructuralPushType {
        NeedsInput = "needs-input",
        Finished = "finished",
        PlanReady = "plan-ready",
    }
}
impl StructuralPushType {
    /// The sentence fragment it reads as in the title.
    const fn verb(self) -> &'static str {
        match self {
            Self::NeedsInput => "needs your input",
            Self::Finished => "finished",
            Self::PlanReady => "has a plan ready",
        }
    }
}

/// `notify_user` rate limits (unified MCP design 2026-10-15 §4.1, §5.6): one push per agent chat per 5 minutes, one per external credential
/// per minute. A person's own request (the GUI, a local client) is not limited.
pub const AGENT_PUSH_THREAD_INTERVAL_MS: i64 = 5 * 60_000;
pub const AGENT_PUSH_CREDENTIAL_INTERVAL_MS: i64 = 60_000;
/// A sign-in alert (a leaked password: right password, wrong code) pushes at most this often.
pub const SIGN_IN_ALERT_INTERVAL_MS: i64 = 15 * 60_000;
/// 429 code of a rate-limited `POST /api/push/notify`.
const PUSH_RATE_LIMITED: &str = "RATE_LIMITED";

/// A caller's limit: at most one push per `interval_ms` under `key`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PushRate {
    pub key: String,
    pub interval_ms: i64,
}

/// Where an agent push counts against a limit: the calling chat, or the external credential; `None`: not limited.
pub fn push_rate_key(principal: Option<&CallerPrincipal>) -> Option<PushRate> {
    todo!()
}

/// Web Push endpoints are always public https URLs. Reject anything else at subscribe time so a stored endpoint can't turn the daemon's
/// outbound web-push POST into a blind SSRF against loopback / link-local / private / metadata addresses.
pub fn is_valid_push_endpoint(raw: &str) -> bool {
    todo!()
}

/// [`PushService::new`]'s options.
#[derive(Clone, Default)]
pub struct PushServiceOptions {
    /// `Date.now` when `None`.
    pub now: Option<Rc<dyn Fn() -> i64>>,
    /// Sees every push past its debounce or rate limit, subscribers or not (the daemon publishes it on the event bus). Its error is
    /// logged.
    pub on_notification: Option<Rc<dyn Fn(&PushNotificationEvent) -> Result<()>>>,
}

/// What came of [`PushService::notify_agent`]. TS: `{ ok, … }`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AgentPushOutcome {
    /// `ok: true`: the devices it reached.
    Sent { sent: i64 },
    /// `ok: false`: its key pushed too recently.
    Limited { retry_after_ms: i64 },
}

/// The one live `push.json`, shared by every call.
type SharedConfig = Rc<RefCell<PushConfig>>;

/// Owns the daemon's Web Push state (push.json): a VAPID keypair generated lazily on first need, plus the set of browser subscriptions.
/// Fires an "attention" push when an agent session rings the terminal bell.
///
/// Security invariants:
/// - push.json is written 0600: `vapid.private_key` is secret material and is NEVER returned by any API (only the public key and a count
///   cross the wire).
/// - Send/persist errors are logged, never thrown into the daemon lifecycle.
/// - A subscription that the push service reports as gone (404/410) is dropped.
pub struct PushService {
    config_path: String,
    logger: Rc<dyn Logger>,
    now: Rc<dyn Fn() -> i64>,
    on_notification: Option<Rc<dyn Fn(&PushNotificationEvent) -> Result<()>>>,
    /// The one read of push.json; it never fails (an unreadable file is the default config).
    loading: RefCell<Option<Promise<SharedConfig>>>,
    /// Last-push timestamp per `<sessionId>:<type>` key, for the per-type debounce.
    last_push_at: RefCell<IndexMap<String, i64>>,
    /// Last agent push per rate key ([`push_rate_key`]), for `notify_user`'s limits.
    last_agent_push_at: RefCell<IndexMap<String, i64>>,
    /// Last sign-in alert, for [`SIGN_IN_ALERT_INTERVAL_MS`].
    last_sign_in_alert_at: Cell<Option<i64>>,
}
impl PushService {
    /// `config_path`: absolute path to push.json. `logger`: `console` when `None`; only `error` is used.
    pub fn new(config_path: impl Into<String>, logger: Option<Rc<dyn Logger>>, opts: PushServiceOptions) -> Rc<Self> {
        Rc::new(Self {
            config_path: config_path.into(),
            logger: logger.unwrap_or_else(console),
            now: opts.now.unwrap_or_else(|| Rc::new(rt::time::now_ms)),
            on_notification: opts.on_notification,
            loading: RefCell::default(),
            last_push_at: RefCell::default(),
            last_agent_push_at: RefCell::default(),
            last_sign_in_alert_at: Cell::new(None),
        })
    }

    /// Triggers lazy VAPID generation; returns only the PUBLIC key + a count.
    pub async fn info(&self) -> Result<PushInfoResponse> {
        todo!()
    }

    /// Upsert a browser subscription, keyed by its endpoint.
    pub async fn subscribe(&self, sub: PushSubscribeRequest) -> Result<()> {
        todo!()
    }

    /// Remove a subscription by endpoint. No-op (no write) when absent.
    pub async fn unsubscribe(&self, endpoint: &str) -> Result<()> {
        todo!()
    }

    /// Bell fallback push for sessions without hook coverage.
    pub async fn notify_attention(&self, session: &SessionSummary) {
        todo!()
    }

    /// Structural push from agent-hook transitions and from the chat activity ladder.
    pub async fn notify_structural(&self, session: &SessionSummary, r#type: StructuralPushType) {
        todo!()
    }

    /// An Orquester approval card opened (unified MCP design 2026-10-15 §7.5; called once per card): "Approval needed: <card title>", the
    /// chat and its project as the body, deep-linked to the session. NO action button (approval happens only on the card) and nothing but
    /// the card's own (already sanitised) title. Debounced per session like every attention push. Never fails.
    pub async fn notify_approval_needed(&self, session: &SessionSummary, card_title: &str) {
        todo!()
    }

    /// An agent's own push (`notify_user`, `POST /api/push/notify`): title and body flattened to safe text and cut to their caps,
    /// deep-linked to `session_id` when given; no action button. `rate` is the caller's limit ([`push_rate_key`]): a key that pushed within
    /// its interval is refused with the wait left, and every accepted call takes its slot, delivered or not, so a limit cannot be probed
    /// around.
    pub async fn notify_agent(&self, input: PushNotifyRequest, rate: Option<PushRate>) -> AgentPushOutcome {
        todo!()
    }

    /// A sign-in alert for the owner (login second factor: a correct password followed by a wrong code, or the global code lockout). At
    /// most one per [`SIGN_IN_ALERT_INTERVAL_MS`], whatever the message; a call inside the interval is dropped. Opens no session. Never
    /// fails.
    pub async fn notify_sign_in_alert(&self, body: &str) {
        todo!()
    }

    /// A finished workflow run's push (workflows spec §5.11). The caller debounces per workflow; this only delivers. Never fails.
    pub async fn notify_workflow_run(&self, payload: WorkflowPushPayload) {
        todo!()
    }

    /// A workflow gate waiting for the person (spec 2026-11-10 §6.4). The engine sends it once per person phase; this only delivers. Never
    /// fails.
    pub async fn notify_workflow_gate(&self, payload: WorkflowGatePushPayload) {
        todo!()
    }

    /// Send a fixed test payload to every subscription; returns the count delivered.
    pub async fn send_test(&self) -> Result<i64> {
        todo!()
    }
}
#[async_trait(?Send)]
impl WorkflowPushSender for PushService {
    async fn notify_workflow_run(&self, payload: WorkflowPushPayload) -> Result<()> {
        PushService::notify_workflow_run(self, payload).await;
        Ok(())
    }
    async fn notify_workflow_gate(&self, payload: WorkflowGatePushPayload) -> Result<()> {
        PushService::notify_workflow_gate(self, payload).await;
        Ok(())
    }
}

/// `POST /api/push/notify` (`PushNotifyRequest` → `PushNotifyResponse`): an agent's Web Push to the user's devices (`notify_user`). Both
/// transports, like the other push routes. The rate limit keys on the request's `principal`, never on anything in the body: an agent chat
/// (and its push always deep-links to that chat, whatever `sessionId` says), an external MCP credential, or nobody for a person's own
/// request. 400 on a bad body, 429 `RATE_LIMITED` with `retryAfterSeconds` past the limit.
pub fn register_push_notify_route(app: &Fastify, push: Rc<PushService>) {
    todo!()
}
