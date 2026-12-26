//! Port of apps/daemon/src/agent-chat/secret-requests.ts
//!
//! Agent chat: the secrets agents ask the user for (`request_secret`, design
//! `2026-10-14-agent-visuals-and-session-tools-design.md` §5 "Secrets").
//!
//! Adapted from T3 Code (MIT): `apps/server/src/secrets/SecretRequests.ts` and the `requestSecret` wait in
//! `apps/server/src/mcp/OrchestratorMcpService.ts`. Unlike T3, nothing here is ever written anywhere: a request lives in this
//! process's memory while its tool call waits, and the value the user types goes from the answer route straight to that waiting
//! call, then nothing here holds it. A daemon restart loses every pending request; the waiting call then answers "Orquester is
//! restarting" and the agent can ask again.
//!
//! The routes are daemon-owned (never proxied to the agent host) and answer with the outcome only. Every client learns of a card
//! opening and closing from the `agentChat.secretRequest` bus event, which carries the request's name, prompt and purpose, never
//! a value.
use fastify::{Fastify, Payload, Reply, RouteOptions};
use indexmap::IndexMap;
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    AgentChatSecretRequestEventPayload, SECRET_REQUEST_TIMEOUT_MS, SECRET_VALUE_MAX_CHARS, SecretRequestAnswerOutcome,
    SecretRequestAnswerResponse, SecretRequestErrorBody, SecretRequestErrorCode, SecretRequestErrorEnvelope, SecretRequestListResponse,
    SecretRequestOutcome, SecretRequestSummary, agent_chat_routes,
};
use orq_session_tools_1::session_tools::contract::{SessionSecretRequestInput, SessionSecretRequestResult, SessionSecretRequests};
use rt::abort::AbortSignal;
use rt::promise::Deferred;
use rt::time::{Timer, set_timeout};
use rt::{Promise, str16};
use serde_json::Value;
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

/// An answer body is a value and a word: anything bigger is refused unread.
const ANSWER_BODY_LIMIT: i64 = 64 * 1024;

/// How long a provided value's call may take to hand its result over before the answer is reported as not delivered. A safety
/// bound only: the route resolves `delivered` as soon as its reply finishes or its connection drops.
const DELIVERY_BOUND_MS: i64 = 30_000;

rt::string_enum! {
    /// What an answer did.
    pub enum SecretAnswerOutcome {
        /// The call's result left the daemon.
        Provided = "provided",
        Declined = "declined",
        /// The call stopped waiting first.
        NotDelivered = "not_delivered",
        /// Handed to the call, whose result had not left the daemon within the bound: it may or may not reach the agent.
        Unconfirmed = "unconfirmed",
    }
}

/// What [`SecretRequestRegistry::new`] takes. A bus or listener failure never strands the waiting call: its error is dropped.
#[derive(Clone)]
pub struct SecretRequestRegistryOptions {
    /// Publish one bus event (`sessions` channel, `SECRET_REQUEST_EVENT_TYPE`).
    pub publish: Rc<dyn Fn(AgentChatSecretRequestEventPayload)>,
    /// A thread's pending set changed (the summary's attention state follows it).
    pub on_change: Option<Rc<dyn Fn(&str)>>,
}
impl SecretRequestRegistryOptions {
    /// `{ publish }`.
    pub fn new(publish: impl Fn(AgentChatSecretRequestEventPayload) + 'static) -> Self {
        Self { publish: Rc::new(publish), on_change: None }
    }
    fn publish(&self, request: &SecretRequestSummary, open: bool, outcome: Option<SecretRequestOutcome>) {
        (self.publish)(AgentChatSecretRequestEventPayload { id: request.session_id.clone(), request: request.clone(), open, outcome });
    }
    fn changed(&self, thread_id: &str) {
        if let Some(on_change) = &self.on_change {
            on_change(thread_id);
        }
    }
}

/// `{ answer: "provide", value }` or `{ answer: "decline" }`.
pub use orq_api_agent_chat_13::api_pkg::agent_chat::SecretRequestAnswerRequest as SecretAnswer;

/// One waiting call.
struct Pending {
    summary: SecretRequestSummary,
    /// The waiting call's own word on whether its result reached the agent host.
    delivered: Option<Promise<bool>>,
    /// End the wait: `(result, announce)`. `announce: false` leaves the close event to the caller.
    settle: Rc<dyn Fn(SessionSecretRequestResult, bool)>,
}

/// The pending secret requests of every thread. [`SessionSecretRequests::request`] opens a card and waits; a provided answer is
/// only reported `provided` once the call's `delivered` resolved true.
pub struct SecretRequestRegistry {
    me: Weak<Self>,
    opts: SecretRequestRegistryOptions,
    pending: RefCell<IndexMap<String, Rc<Pending>>>,
}

impl SecretRequestRegistry {
    pub fn new(opts: SecretRequestRegistryOptions) -> Rc<Self> {
        Rc::new_cyclic(|me| Self { me: me.clone(), opts, pending: RefCell::default() })
    }

    /// The thread's pending requests, oldest first.
    pub fn list(&self, thread_id: &str) -> Vec<SecretRequestSummary> {
        let mut list: Vec<SecretRequestSummary> =
            self.pending.borrow().values().map(|entry| entry.summary.clone()).filter(|summary| summary.session_id == thread_id).collect();
        rt::sort::sort_by(&mut list, |a, b| rt::intl::locale_compare(&a.created_at, &b.created_at));
        list
    }

    /// Answer one of `thread_id`'s requests; `None` when it has none by that id: already answered, ended, or another thread's.
    /// Starts at the call. A declined one settles at once. A provided value goes to the waiting call at once, and the card's close
    /// waits for that call's word on its result: `Provided` once it was handed to the agent host; `NotDelivered` when it was
    /// dropped, and the card closes `cancelled`; `Unconfirmed` when no word came within the delivery bound: the call did receive
    /// the value, so the card closes `provided`, but whether the agent got it is unknown.
    pub fn answer(&self, thread_id: &str, request_id: &str, answer: SecretAnswer) -> Promise<Option<SecretAnswerOutcome>> {
        let entry = self.pending.borrow().get(request_id).filter(|entry| entry.summary.session_id == thread_id).cloned();
        let Some(entry) = entry else { return Promise::resolved(None) };
        let SecretAnswer::Provide { value } = answer else {
            (entry.settle)(SessionSecretRequestResult::Declined, true);
            return Promise::resolved(Some(SecretAnswerOutcome::Declined));
        };
        (entry.settle)(SessionSecretRequestResult::Provided { value }, false);
        let opts = self.opts.clone();
        rt::spawn(async move {
            let outcome = bounded_delivery(entry.delivered.clone()).await;
            // Unconfirmed: the call did receive it; whether its result got out is unknown.
            let closed = match outcome {
                SecretAnswerOutcome::NotDelivered => SecretRequestOutcome::Cancelled,
                _ => SecretRequestOutcome::Provided,
            };
            opts.publish(&entry.summary, false, Some(closed));
            Some(outcome)
        })
    }
}

impl SessionSecretRequests for SecretRequestRegistry {
    fn request(
        &self,
        thread_id: &str,
        input: SessionSecretRequestInput,
        signal: AbortSignal,
        delivered: Option<Promise<bool>>,
    ) -> Promise<SessionSecretRequestResult> {
        if signal.aborted() {
            return Promise::resolved(SessionSecretRequestResult::Cancelled);
        }
        let summary = SecretRequestSummary {
            request_id: rt::crypto::random_uuid(),
            session_id: thread_id.to_owned(),
            name: input.name,
            prompt: input.prompt,
            purpose: input.purpose.filter(|purpose| !purpose.is_empty()),
            created_at: rt::date::now_iso(),
        };
        let answer = Deferred::<SessionSecretRequestResult>::new();
        let deadline: Rc<RefCell<Option<Timer>>> = Rc::default();
        let on_abort = Rc::new(Cell::new(None));
        let settle = {
            let (me, summary, signal) = (self.me.clone(), summary.clone(), signal.clone());
            let (answer, deadline, on_abort) = (answer.clone(), deadline.clone(), on_abort.clone());
            Rc::new(move |result: SessionSecretRequestResult, announce: bool| {
                let Some(timer) = deadline.take() else { return };
                timer.clear();
                if let Some(id) = on_abort.take() {
                    signal.off(id);
                }
                if let Some(me) = me.upgrade() {
                    me.pending.borrow_mut().shift_remove(&summary.request_id);
                    if announce {
                        me.opts.publish(&summary, false, Some(result.outcome()));
                    }
                    me.opts.changed(&summary.session_id);
                }
                // The value leaves here, once, into the call that asked.
                answer.resolve(result);
            })
        };
        {
            let settle = settle.clone();
            let timer = set_timeout(SECRET_REQUEST_TIMEOUT_MS, move || settle(SessionSecretRequestResult::TimedOut, true));
            *deadline.borrow_mut() = Some(timer.unref());
        }
        let entry = Rc::new(Pending { summary: summary.clone(), delivered, settle: settle.clone() });
        self.pending.borrow_mut().insert(summary.request_id.clone(), entry);
        on_abort.set(Some(signal.on_abort(move |_| settle(SessionSecretRequestResult::Cancelled, true))));
        self.opts.publish(&summary, true, None);
        self.opts.changed(thread_id);
        answer.promise()
    }
}

/// The route's word (`Provided` where no route is involved, `NotDelivered` when the result was dropped), or `Unconfirmed` past
/// [`DELIVERY_BOUND_MS`].
async fn bounded_delivery(delivered: Option<Promise<bool>>) -> SecretAnswerOutcome {
    let Some(delivered) = delivered else { return SecretAnswerOutcome::Provided };
    match rt::time::timeout(DELIVERY_BOUND_MS, delivered).await {
        Some(true) => SecretAnswerOutcome::Provided,
        Some(false) => SecretAnswerOutcome::NotDelivered,
        None => SecretAnswerOutcome::Unconfirmed,
    }
}

fn refuse(reply: &Reply, code: SecretRequestErrorCode, message: &str) -> rt::Result<Payload> {
    let status = match code {
        SecretRequestErrorCode::ThreadNotFound | SecretRequestErrorCode::SecretRequestNotFound => 404,
        SecretRequestErrorCode::SecretNotDelivered => 409,
        SecretRequestErrorCode::InvalidArgument => 400,
    };
    reply.code(status).send_json(&SecretRequestErrorEnvelope { error: SecretRequestErrorBody { code, message: message.to_owned() } })
}

/// The answer body, or `None`. The value is checked for shape and size only and passed on exactly as typed: an all-whitespace value
/// is refused, nothing is trimmed; no message ever quotes it.
fn parse_secret_answer(body: &Value) -> Option<SecretAnswer> {
    match body.get("answer")?.as_str()? {
        "decline" => Some(SecretAnswer::Decline),
        "provide" => {
            let value = body.get("value")?.as_str()?;
            let readable = !str16::trim(value).is_empty() && str16::len(value) as i64 <= SECRET_VALUE_MAX_CHARS as i64;
            readable.then(|| SecretAnswer::Provide { value: value.to_owned() })
        }
        _ => None,
    }
}

/// The shared builder's path with its percent-encoded `:param` placeholders decoded (as `proxy_routes.rs`).
fn pattern(path: &str) -> String {
    rt::uri::decode_uri_component(path).expect("a route path decodes")
}

/// What [`register_secret_request_routes`] needs.
#[derive(Clone)]
pub struct SecretRequestRouteDeps {
    pub registry: Rc<SecretRequestRegistry>,
    /// True when the id is a chat session this daemon knows.
    pub is_chat_session: Rc<dyn Fn(&str) -> bool>,
}

/// `GET /api/sessions/:id/secret-requests` and `POST …/:requestId`, on both transports: remote HTTP's auth hook guards them as
/// every chat route.
pub fn register_secret_request_routes(app: &Fastify, deps: SecretRequestRouteDeps) {
    const NO_THREAD: &str = "No chat session with that id.";
    let deps = Rc::new(deps);
    {
        let deps = deps.clone();
        app.get(&pattern(&agent_chat_routes::secret_requests(":id")), move |request, reply| {
            let deps = deps.clone();
            async move {
                let id = request.param("id");
                if !(deps.is_chat_session)(id) {
                    return refuse(&reply, SecretRequestErrorCode::ThreadNotFound, NO_THREAD);
                }
                Ok(Payload::json(&SecretRequestListResponse { requests: deps.registry.list(id) }))
            }
        });
    }
    let options = RouteOptions::body_limit(ANSWER_BODY_LIMIT);
    app.post_with(&pattern(&agent_chat_routes::secret_request(":id", ":requestId")), options, move |request, reply| {
        let deps = deps.clone();
        async move {
            let (id, request_id) = (request.param("id"), request.param("requestId"));
            if !(deps.is_chat_session)(id) {
                return refuse(&reply, SecretRequestErrorCode::ThreadNotFound, NO_THREAD);
            }
            let Some(answer) = request.body_value().as_ref().and_then(parse_secret_answer) else {
                let message = format!(
                    r#"Send {{"answer":"decline"}} or {{"answer":"provide","value":<1–{SECRET_VALUE_MAX_CHARS} characters>}}."#
                );
                return refuse(&reply, SecretRequestErrorCode::InvalidArgument, &message);
            };
            let outcome = match deps.registry.answer(id, request_id, answer).await {
                None => {
                    let message = "This request was already answered or has ended.";
                    return refuse(&reply, SecretRequestErrorCode::SecretRequestNotFound, message);
                }
                Some(SecretAnswerOutcome::NotDelivered) => {
                    let message = "The agent stopped waiting before your answer reached it; it was discarded, not sent.";
                    return refuse(&reply, SecretRequestErrorCode::SecretNotDelivered, message);
                }
                Some(SecretAnswerOutcome::Provided) => SecretRequestAnswerOutcome::Provided,
                Some(SecretAnswerOutcome::Declined) => SecretRequestAnswerOutcome::Declined,
                Some(SecretAnswerOutcome::Unconfirmed) => SecretRequestAnswerOutcome::Unconfirmed,
            };
            Ok(Payload::json(&SecretRequestAnswerResponse { ok: true, outcome }))
        }
    });
}

#[cfg(test)]
#[path = "secret_requests_test.rs"]
mod secret_requests_test;
