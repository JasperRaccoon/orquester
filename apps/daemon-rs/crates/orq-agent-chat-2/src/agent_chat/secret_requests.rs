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
use fastify::Fastify;
use indexmap::IndexMap;
use orq_api_agent_chat_13::api_pkg::agent_chat::{AgentChatSecretRequestEventPayload, SecretRequestSummary};
use orq_session_tools_1::session_tools::contract::{SessionSecretRequestInput, SessionSecretRequestResult, SessionSecretRequests};
use rt::Promise;
use rt::abort::AbortSignal;
use std::cell::RefCell;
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
        todo!()
    }

    /// Answer one of `thread_id`'s requests; `None` when it has none by that id: already answered, ended, or another thread's.
    /// Starts at the call. A declined one settles at once. A provided value goes to the waiting call at once, and the card's close
    /// waits for that call's word on its result: `Provided` once it was handed to the agent host; `NotDelivered` when it was
    /// dropped, and the card closes `cancelled`; `Unconfirmed` when no word came within the delivery bound: the call did receive
    /// the value, so the card closes `provided`, but whether the agent got it is unknown.
    pub fn answer(&self, thread_id: &str, request_id: &str, answer: SecretAnswer) -> Promise<Option<SecretAnswerOutcome>> {
        todo!()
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
        todo!()
    }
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
    todo!()
}
