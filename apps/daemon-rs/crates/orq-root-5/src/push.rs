//! Port of apps/daemon/src/push.ts
use crate::repo_identities::safe_fetch::{LookupAll, default_lookup_all, pinned_lookup, vet_host};
use async_trait::async_trait;
use fastify::Fastify;
use futures::future::join_all;
use indexmap::IndexMap;
use orq_api_5::api_pkg::{
    PUSH_NOTIFY_BODY_MAX_CHARS, PUSH_NOTIFY_TITLE_MAX_CHARS, PushInfoResponse, PushNotificationEvent, PushNotificationKind, PushNotifyRequest,
    PushNotifyResponse, PushSubscribeRequest, SessionSummary, sanitize_approval_label, sanitize_approval_prose,
};
use orq_api_agent_chat_13::api_pkg::agent_chat::CallerPrincipal;
use orq_config_3::config_pkg::{PushConfig, PushSubscriptionKeys, PushSubscriptionRecord, PushVapidKeys, create_default_push_config, parse_push_config};
use orq_root_1::abortable::abortable;
use orq_root_1::agent_hooks::{WriteFileAtomicOptions, write_file_atomic};
use orq_workflows_1::workflows::notifier::{WorkflowGatePushPayload, WorkflowPushPayload, WorkflowPushSender};
use rt::abort::AbortSignal;
use rt::console::{Logger, console};
use rt::fs;
use rt::http::{Agent, AgentOptions};
use rt::json::{Map, Value};
use rt::path::basename;
use rt::url::Url;
use rt::{Error, Promise, Result, json, re, str16};
use serde_json::json;
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use web_push_js::{PushSubscription, RequestOptions, VapidDetails, generate_vapid_keys, send_notification};

/// VAPID `sub` claim: a contact URI, per the Web Push spec.
const VAPID_SUBJECT: &str = "mailto:orquester@example.com";

/// Minimum gap between attention pushes for the SAME session (avoids bell spam).
const DEBOUNCE_MS: i64 = 30_000;
/// How long one push service may take to accept a push.
const PUSH_SEND_TIMEOUT_MS: i64 = 30_000;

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

/// `notify_user` rate limits: one push per agent chat per 5 minutes, one per external credential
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
    match principal? {
        CallerPrincipal::Agent(agent) => Some(PushRate { key: format!("thread:{}", agent.thread_id), interval_ms: AGENT_PUSH_THREAD_INTERVAL_MS }),
        CallerPrincipal::External { credential_id } => {
            let credential = credential_id.as_deref().unwrap_or("external");
            Some(PushRate { key: format!("credential:{credential}"), interval_ms: AGENT_PUSH_CREDENTIAL_INTERVAL_MS })
        }
        CallerPrincipal::User => None,
    }
}

/// Web Push endpoints are always public https URLs. Reject anything else at subscribe time so a stored endpoint can't turn the daemon's
/// outbound web-push POST into a blind SSRF against loopback / link-local / private / metadata addresses. This reads the name only; the
/// addresses it resolves to are checked at every send.
pub fn is_valid_push_endpoint(raw: &str) -> bool {
    let Ok(url) = Url::parse(raw) else { return false };
    if url.protocol() != "https:" {
        return false;
    }
    // Without the root dot: "localhost." resolves like "localhost".
    let host = url.hostname().to_lowercase();
    let host = host.trim_end_matches('.');
    let refused = matches!(host, "localhost" | "169.254.169.254" | "metadata.google.internal" | "0.0.0.0" | "::1")
        || host.ends_with(".localhost")
        || host.ends_with(".local")
        || ["127.", "10.", "192.168.", "169.254."].iter().any(|private| host.starts_with(private))
        || re!(r"^172\.(1[6-9]|2\d|3[0-1])\.").test(host)
        || host.starts_with('['); // reject bracketed IPv6 literals (fc00::/7, fe80::, ::1)
    !refused
}

/// [`PushService::new`]'s options.
#[derive(Clone, Default)]
pub struct PushServiceOptions {
    /// `Date.now` when `None`.
    pub now: Option<Rc<dyn Fn() -> i64>>,
    /// Sees every push past its debounce or rate limit, subscribers or not (the daemon publishes it on the event bus). Its error is
    /// logged.
    pub on_notification: Option<Rc<dyn Fn(&PushNotificationEvent) -> Result<()>>>,
    /// Resolves the push services' hosts; the system's resolver when `None`.
    pub lookup: Option<LookupAll>,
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
/// - A push.json that cannot be read is never written over: every device is subscribed with the key in it.
/// - A subscription that the push service reports as gone (404/410) is dropped.
pub struct PushService {
    config_path: String,
    logger: Rc<dyn Logger>,
    now: Rc<dyn Fn() -> i64>,
    on_notification: Option<Rc<dyn Fn(&PushNotificationEvent) -> Result<()>>>,
    lookup: LookupAll,
    /// The one read of push.json; a failed one is forgotten.
    loading: RefCell<Option<Promise<Result<SharedConfig>>>>,
    /// The latest write of push.json, for the next one to wait on.
    writes: RefCell<Promise<Result<()>>>,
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
            lookup: opts.lookup.unwrap_or_else(default_lookup_all),
            loading: RefCell::default(),
            writes: RefCell::new(Promise::resolved(Ok(()))),
            last_push_at: RefCell::default(),
            last_agent_push_at: RefCell::default(),
            last_sign_in_alert_at: Cell::new(None),
        })
    }

    // --- Persistence ---

    /// The one live config. An error when push.json cannot be read; the next call reads it again.
    async fn load(&self) -> Result<SharedConfig> {
        let loading = self.loading.borrow().clone();
        let loading = loading.unwrap_or_else(|| {
            let loading = rt::spawn(read_config(self.config_path.clone(), self.logger.clone()));
            *self.loading.borrow_mut() = Some(loading.clone());
            loading
        });
        let loaded = loading.clone().await;
        if loaded.is_err() {
            // A caller that waited on the same read may have started the next one.
            self.loading.borrow_mut().take_if(|current| current.ptr_eq(&loading));
        }
        loaded
    }

    /// Persist atomically at 0600: push.json holds the VAPID private key at rest. Writes run one after another, each with the config as
    /// it is when it runs, so the last one carries every change.
    async fn persist(&self, config: &SharedConfig) -> Result<()> {
        let (path, config, previous) = (self.config_path.clone(), config.clone(), self.writes.borrow().clone());
        let written = rt::spawn(async move {
            let _ = previous.await;
            let text = format!("{}\n", json::stringify_pretty(&*config.borrow(), 2));
            write_file_atomic(&path, &text, 0o600, false, WriteFileAtomicOptions::default()).await
        });
        self.writes.replace(written.clone());
        written.await
    }

    /// Lazily generate + persist the VAPID keypair on first need.
    async fn ensure_vapid(&self) -> Result<PushVapidKeys> {
        let config = self.load().await?;
        let known = config.borrow().vapid.clone();
        if let Some(vapid) = known {
            return Ok(vapid);
        }
        let keys = generate_vapid_keys();
        let vapid = PushVapidKeys { public_key: keys.public_key, private_key: keys.private_key, subject: VAPID_SUBJECT.into() };
        config.borrow_mut().vapid = Some(vapid.clone());
        self.persist(&config).await?;
        Ok(vapid)
    }

    // --- Public API ---

    /// Triggers lazy VAPID generation; returns only the PUBLIC key + a count.
    pub async fn info(&self) -> Result<PushInfoResponse> {
        let vapid = self.ensure_vapid().await?;
        let config = self.load().await?;
        let subscription_count = config.borrow().subscriptions.len() as i64;
        Ok(PushInfoResponse { supported: true, vapid_public_key: vapid.public_key, subscription_count })
    }

    /// Upsert a browser subscription, keyed by its endpoint.
    pub async fn subscribe(&self, sub: PushSubscribeRequest) -> Result<()> {
        if !is_valid_push_endpoint(&sub.endpoint) {
            return Err(Error::new("invalid push endpoint"));
        }
        let config = self.load().await?;
        let record = PushSubscriptionRecord {
            endpoint: sub.endpoint,
            keys: PushSubscriptionKeys { p256dh: sub.keys.p256dh, auth: sub.keys.auth },
            created_at: rt::date::now_iso(),
            user_agent: sub.user_agent.filter(|agent| !agent.is_empty()),
        };
        {
            let subscriptions = &mut config.borrow_mut().subscriptions;
            subscriptions.retain(|known| known.endpoint != record.endpoint);
            subscriptions.push(record);
        }
        self.persist(&config).await
    }

    /// Remove a subscription by endpoint. No-op (no write) when absent.
    pub async fn unsubscribe(&self, endpoint: &str) -> Result<()> {
        let config = self.load().await?;
        let removed = {
            let subscriptions = &mut config.borrow_mut().subscriptions;
            let before = subscriptions.len();
            subscriptions.retain(|known| known.endpoint != endpoint);
            subscriptions.len() != before
        };
        if removed { self.persist(&config).await } else { Ok(()) }
    }

    /// Debounce guard keyed by `<sessionId>:<type>`. Evicts stale entries (so the map stays bounded: session ids are never otherwise
    /// removed on close), then returns true if `key` pushed within the last [`DEBOUNCE_MS`].
    fn debounced(&self, key: String, now: i64) -> bool {
        let mut last_push_at = self.last_push_at.borrow_mut();
        last_push_at.retain(|_, at| now - *at < DEBOUNCE_MS);
        if now - last_push_at.get(&key).copied().unwrap_or(0) < DEBOUNCE_MS {
            return true;
        }
        last_push_at.insert(key, now);
        false
    }

    /// Bell fallback push for sessions without hook coverage.
    pub async fn notify_attention(&self, session: &SessionSummary) {
        self.notify(session, "bell", PushNotificationKind::Attention, "needs your attention").await;
    }

    /// Structural push from agent-hook transitions and from the chat activity ladder.
    pub async fn notify_structural(&self, session: &SessionSummary, r#type: StructuralPushType) {
        let kind = match r#type {
            StructuralPushType::NeedsInput => PushNotificationKind::NeedsInput,
            StructuralPushType::Finished => PushNotificationKind::Finished,
            StructuralPushType::PlanReady => PushNotificationKind::PlanReady,
        };
        self.notify(session, r#type.as_str(), kind, r#type.verb()).await;
    }

    /// An Orquester approval card opened (called once per card): "Approval needed: <card title>", the
    /// chat and its project as the body, deep-linked to the session. NO action button (approval happens only on the card) and nothing but
    /// the card's own (already sanitised) title. Debounced per session like every attention push. Never fails.
    pub async fn notify_approval_needed(&self, session: &SessionSummary, card_title: &str) {
        if self.debounced(format!("{}:approval", session.id), (self.now)()) {
            return;
        }
        let project = basename(&session.project_path);
        let body = if project.is_empty() { session.title.clone() } else { format!("{} in {project}", session.title) };
        let event = PushNotificationEvent {
            kind: PushNotificationKind::Approval,
            title: sanitize_approval_label(&format!("Approval needed: {card_title}"), Some(PUSH_NOTIFY_TITLE_MAX_CHARS)),
            body: sanitize_approval_label(&body, Some(PUSH_NOTIFY_BODY_MAX_CHARS)),
            tag: format!("session-{}", session.id),
            session_id: Some(session.id.clone()),
            ..Default::default()
        };
        self.send_or_log(event, "approval push failed").await;
    }

    /// An agent's own push (`notify_user`, `POST /api/push/notify`): title and body flattened to safe text and cut to their caps,
    /// deep-linked to `session_id` when given; no action button. `rate` is the caller's limit ([`push_rate_key`]): a key that pushed within
    /// its interval is refused with the wait left, and every accepted call takes its slot, delivered or not, so a limit cannot be probed
    /// around.
    pub async fn notify_agent(&self, input: PushNotifyRequest, rate: Option<PushRate>) -> AgentPushOutcome {
        if let Some(rate) = rate {
            let now = (self.now)();
            let mut last_agent_push_at = self.last_agent_push_at.borrow_mut();
            last_agent_push_at.retain(|_, at| now - *at < AGENT_PUSH_THREAD_INTERVAL_MS);
            if let Some(last) = last_agent_push_at.get(&rate.key).filter(|last| now - **last < rate.interval_ms) {
                return AgentPushOutcome::Limited { retry_after_ms: rate.interval_ms - (now - last) };
            }
            last_agent_push_at.insert(rate.key, now);
        }
        let title = sanitize_approval_label(&input.title, Some(PUSH_NOTIFY_TITLE_MAX_CHARS));
        let body = input.body.map_or_else(String::new, |body| safe_prose(&body));
        let session_id = input.session_id.filter(|id| !id.is_empty());
        let tag = session_id.as_ref().map_or_else(|| "orquester-agent".into(), |id| format!("session-{id}"));
        let event = PushNotificationEvent { kind: PushNotificationKind::Agent, title, body, tag, session_id, ..Default::default() };
        AgentPushOutcome::Sent { sent: self.send_or_log(event, "agent push failed").await }
    }

    /// A sign-in alert for the owner (login second factor: a correct password followed by a wrong code, or the global code lockout). At
    /// most one per [`SIGN_IN_ALERT_INTERVAL_MS`], whatever the message; a call inside the interval is dropped. Opens no session. Never
    /// fails.
    pub async fn notify_sign_in_alert(&self, body: &str) {
        let now = (self.now)();
        if self.last_sign_in_alert_at.get().is_some_and(|last| now - last < SIGN_IN_ALERT_INTERVAL_MS) {
            return;
        }
        self.last_sign_in_alert_at.set(Some(now));
        let event = PushNotificationEvent {
            kind: PushNotificationKind::Agent,
            title: "Orquester sign-in alert".into(),
            body: safe_prose(body),
            tag: "orquester-sign-in".into(),
            ..Default::default()
        };
        self.send_or_log(event, "sign-in alert push failed").await;
    }

    async fn notify(&self, session: &SessionSummary, r#type: &str, kind: PushNotificationKind, verb: &str) {
        if self.debounced(format!("{}:{type}", session.id), (self.now)()) {
            return;
        }
        let project = basename(&session.project_path);
        let title = if project.is_empty() { format!("{} {verb}", session.title) } else { format!("{} in {project} {verb}", session.title) };
        let tag = format!("session-{}", session.id);
        let event = PushNotificationEvent { kind, title, tag, session_id: Some(session.id.clone()), ..Default::default() };
        self.send_or_log(event, "push notify failed").await;
    }

    /// A finished workflow run's push. The caller debounces per workflow; this only delivers. Never fails.
    pub async fn notify_workflow_run(&self, payload: WorkflowPushPayload) {
        self.send_or_log(workflow_event(payload, None), "workflow push failed").await;
    }

    /// A workflow gate waiting for the person. The engine sends it once per person phase; this only delivers. Never
    /// fails.
    pub async fn notify_workflow_gate(&self, payload: WorkflowGatePushPayload) {
        self.send_or_log(workflow_event(payload.push, Some(payload.gate_id)), "workflow gate push failed").await;
    }

    /// Send a fixed test payload to every subscription; returns the count delivered.
    pub async fn send_test(&self) -> Result<i64> {
        let payload = json!({
            "title": "Orquester test notification",
            "body": "Push notifications are working.",
            "tag": "orquester-test",
            "sessionId": ""
        });
        self.deliver(json::stringify(&payload)).await
    }

    // --- Internals ---

    /// Hand a push to the observer, then to every subscription. The Web Push payload is the event without its `kind`, with `sessionId`
    /// always present ("" when the push opens no session) as the service worker reads it.
    async fn send(&self, event: PushNotificationEvent) -> Result<i64> {
        if let Some(on_notification) = &self.on_notification
            && let Err(error) = on_notification(&event)
        {
            self.logger.error(&format!("push observer failed {error:?}"));
        }
        let mut payload: Map<String, Value> = json::from_value(json::to_value(&event))?;
        payload.shift_remove("kind");
        payload.entry("sessionId").or_insert_with(|| "".into());
        self.deliver(json::stringify(&payload)).await
    }

    /// [`Self::send`]; a failure is logged and reached nobody.
    async fn send_or_log(&self, event: PushNotificationEvent, failure: &str) -> i64 {
        self.send(event).await.unwrap_or_else(|error| {
            self.logger.error(&format!("{failure} {error:?}"));
            0
        })
    }

    /// Send `payload` to every subscription; drop any the push service reports as gone (404/410) and persist. Returns how many were
    /// accepted. An error when push.json cannot be read, or a new VAPID key cannot be saved.
    ///
    /// A host that resolves to a non-public address is refused, and the connection goes to the checked addresses only.
    async fn deliver(&self, payload: String) -> Result<i64> {
        let vapid = self.ensure_vapid().await?;
        let config = self.load().await?;
        let subscriptions = config.borrow().subscriptions.clone();
        if subscriptions.is_empty() {
            return Ok(0);
        }

        let details = VapidDetails::new(vapid.subject, vapid.public_key, vapid.private_key);
        let (sent, dead) = (Cell::new(0), RefCell::new(Vec::new()));
        let sending = subscriptions.iter().map(|sub| async {
            let send = async {
                let url = Url::parse(&sub.endpoint)?;
                let signal = AbortSignal::timeout(PUSH_SEND_TIMEOUT_MS);
                let addresses = vet_host(url.hostname(), &self.lookup, &signal).await?;
                let agent = Agent::https(AgentOptions { lookup: Some(pinned_lookup(url.hostname(), addresses)), ..Default::default() });
                let target = PushSubscription::new(&sub.endpoint, &sub.keys.p256dh, &sub.keys.auth);
                let options = RequestOptions {
                    vapid_details: Some(details.clone()),
                    timeout: Some(PUSH_SEND_TIMEOUT_MS),
                    agent: Some(agent),
                    ..Default::default()
                };
                let payload = payload.clone();
                let sending = rt::spawn(async move { send_notification(&target, payload, options).await.map(drop) });
                abortable(sending, &signal, |_| Error::new(format!("{} did not answer in time", url.hostname()))).await
            };
            match send.await {
                Ok(_) => sent.set(sent.get() + 1),
                Err(error) if matches!(error.prop("statusCode").and_then(Value::as_i64), Some(404 | 410)) => {
                    dead.borrow_mut().push(sub.endpoint.clone());
                }
                Err(error) => self.logger.error(&format!("push send failed {error:?}")),
            }
        });
        join_all(sending).await;

        let dead = dead.into_inner();
        if !dead.is_empty() {
            config.borrow_mut().subscriptions.retain(|sub| !dead.contains(&sub.endpoint));
            if let Err(error) = self.persist(&config).await {
                self.logger.error(&format!("push persist failed {error:?}"));
            }
        }
        Ok(sent.get())
    }
}

/// push.json as saved; the default when there is none, or when it is corrupt and was moved aside.
async fn read_config(path: String, logger: Rc<dyn Logger>) -> Result<SharedConfig> {
    let text = match fs::read_file_to_string(&path).await {
        Ok(text) => text,
        Err(error) if error.code() == Some("ENOENT") => return Ok(Rc::new(RefCell::new(create_default_push_config()))),
        Err(error) => return Err(error),
    };
    let config = match json::parse(&text).and_then(|raw| parse_push_config(&raw)) {
        Ok(config) => config,
        Err(_) => {
            let aside = format!("{path}.corrupt-{}", rt::date::now_iso().replace([':', '.'], "-"));
            fs::rename(&path, &aside).await?;
            // Without the parse error, which quotes the file: it holds the private key.
            logger.error(&format!("push.json was corrupt and was moved to {aside}; every device has to subscribe to notifications again."));
            create_default_push_config()
        }
    };
    Ok(Rc::new(RefCell::new(config)))
}

/// Agent prose as a push shows it.
fn safe_prose(text: &str) -> String {
    str16::trim(&sanitize_approval_prose(text, Some(PUSH_NOTIFY_BODY_MAX_CHARS))).into()
}

fn workflow_event(payload: WorkflowPushPayload, gate_id: Option<String>) -> PushNotificationEvent {
    let WorkflowPushPayload { title, body, tag, workflow_id, run_id } = payload;
    PushNotificationEvent {
        kind: PushNotificationKind::Workflow,
        title,
        body,
        tag,
        session_id: None,
        workflow_id: Some(workflow_id),
        run_id: Some(run_id),
        gate_id,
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
    app.post("/api/push/notify", move |request, reply| {
        let push = push.clone();
        async move {
            let refuse = |message: String| reply.code(400).send(json!({ "code": "INVALID_ARGUMENT", "message": message }));
            let body = request.body();
            let title = str16::trim(body.get("title").and_then(Value::as_str).unwrap_or_default());
            // Empty once flattened to the safe text the push shows (only control or format characters): refused, no slot taken.
            if title.is_empty()
                || str16::len(title) > PUSH_NOTIFY_TITLE_MAX_CHARS
                || sanitize_approval_label(title, Some(PUSH_NOTIFY_TITLE_MAX_CHARS)).is_empty()
            {
                return refuse(format!("title is required, at most {PUSH_NOTIFY_TITLE_MAX_CHARS} characters."));
            }
            let is_text = |value: Option<&Value>, max: usize| value.is_none_or(|value| value.as_str().is_some_and(|text| str16::len(text) <= max));
            if !is_text(body.get("body"), PUSH_NOTIFY_BODY_MAX_CHARS) {
                return refuse(format!("body must be text of at most {PUSH_NOTIFY_BODY_MAX_CHARS} characters."));
            }
            if !is_text(body.get("sessionId"), 200) {
                return refuse("sessionId must be a session id.".into());
            }
            let principal = request.get::<CallerPrincipal>("principal");
            let session_id = match &principal {
                Some(CallerPrincipal::Agent(agent)) => Some(agent.thread_id.as_str()),
                _ => body.get("sessionId").and_then(Value::as_str),
            };
            let input = PushNotifyRequest {
                title: title.into(),
                body: body.get("body").and_then(Value::as_str).filter(|text| !str16::trim(text).is_empty()).map(str::to_owned),
                session_id: session_id.filter(|id| !id.is_empty()).map(str::to_owned),
            };
            match push.notify_agent(input, push_rate_key(principal.as_ref())).await {
                AgentPushOutcome::Limited { retry_after_ms } => {
                    let retry_after_seconds = (retry_after_ms as f64 / 1000.0).ceil().max(1.0) as i64;
                    let message = format!("Too many notifications: try again in {retry_after_seconds} s.");
                    reply.code(429).send(json!({ "code": PUSH_RATE_LIMITED, "message": message, "retryAfterSeconds": retry_after_seconds }))
                }
                AgentPushOutcome::Sent { sent } => reply.send_json(&PushNotifyResponse { sent }),
            }
        }
    });
}
