//! Port of apps/daemon/src/agent-chat/tool-approvals.ts
//!
//! Agent chat: Orquester approval cards (unified MCP design 2026-10-15 §7): the registry of pending cards and their routes.
//! Modelled on `secret_requests.rs`.
//!
//! A chat agent's Admin call and a call across a project boundary its permission mode does not cover each open a CARD (`admin` |
//! `boundary`; `toolset` only from older builds) in the chat. The call waits here for the user's answer on the card route, the
//! card's deadline (`ADMIN_APPROVAL_TIMEOUT_MS`, injected clock), or its `signal` (tool-call abort, Stop, the session ending, the
//! host's connection dropping), and nothing else ever settles it: never `respond_to_request`, never a provider request route.
//!
//! - **Memory only.** Pending cards and the secrets an answer carries live in this process. A small journal (ids only: no title,
//!   preview, argument or value) records which cards are open, so a daemon that died with cards pending resolves each one as
//!   `cancelled` at its next boot ([`ToolApprovalRegistry::recover`]). A card is never approved by anything but an answer.
//! - **Secrets** typed into a card go from the answer body to the waiting call, once, and are never stored, logged, broadcast or
//!   returned.
//! - **Text safety.** Every string of a card is sanitised before anyone sees it (`parse_tool_approval_summary`).
//! - **One log line per decision**: thread, tool, kind, family, outcome (+ the grant scope), never arguments, previews or values.
//!
//! Routes (both transports; remote HTTP's bearer hook guards them like every chat route): `GET toolApprovals(id)`, `GET`/`POST
//! toolApproval(id, aid)`. Only a person answers: a request carrying an agent or external principal is refused 403.
use fastify::{Fastify, Request};
use indexmap::IndexMap;
use orq_api_5::api_pkg::{
    ApprovalFamily, ApprovalKind, ApprovalPreviewSection, ToolApprovalGrantScope, ToolApprovalRememberOption, ToolApprovalScope,
    ToolApprovalSecretField,
};
use orq_api_agent_chat_13::api_pkg::agent_chat::principal::CallerPrincipal;
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    AgentChatToolApprovalEventPayload, ToolApprovalAnswer, ToolApprovalAnswerResponse, ToolApprovalErrorCode, ToolApprovalSummary,
};
use orq_mcp_catalog_1::mcp::catalog::contract::ApprovalOutcome;
use rt::abort::AbortSignal;
use rt::console::Logger;
use rt::time::{self, Timer};
use rt::{ErrorClass, LocalBoxFuture, Promise};
use serde_json::{Map, Value};
use std::any::Any;
use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

// --- Inputs and hooks ---

/// A card to open. Strings may be agent-derived: the registry sanitises every one.
#[derive(Clone, Debug, PartialEq)]
pub struct ToolApprovalOpenInput {
    pub thread_id: String,
    pub tool: String,
    pub kind: ApprovalKind,
    pub family: ApprovalFamily,
    pub title: String,
    pub scope: ToolApprovalScope,
    pub reason: Option<String>,
    /// The WHOLE preview; the summary the bus and list carry is cut from it.
    pub sections: Vec<ApprovalPreviewSection>,
    pub secret_fields: Vec<ToolApprovalSecretField>,
    pub grant_options: Vec<ToolApprovalGrantScope>,
    /// A second way to approve that the tool remembers (`ToolApprovalSummary::remember_option`).
    pub remember_option: Option<ToolApprovalRememberOption>,
}

/// A refusal of one answer, before the card settles (the card stays pending).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolApprovalAnswerRefusal {
    pub code: ToolApprovalErrorCode,
    pub message: String,
    /// The HTTP status (default: 409 for `APPROVAL_NOT_PENDING`, 503 for `AGENT_TOOLS_UNAVAILABLE`, else 400).
    pub status: Option<i64>,
}
impl ToolApprovalAnswerRefusal {
    pub fn new(code: ToolApprovalErrorCode, message: impl Into<String>) -> Self {
        Self { code, message: message.into(), status: None }
    }
    /// `new ToolApprovalAnswerRefusal(code, message, status)`.
    pub fn with_status(code: ToolApprovalErrorCode, message: impl Into<String>, status: i64) -> Self {
        Self { code, message: message.into(), status: Some(status) }
    }
}
impl ErrorClass for ToolApprovalAnswerRefusal {
    fn name(&self) -> Cow<'static, str> {
        "ToolApprovalAnswerRefusal".into()
    }
    fn message(&self) -> String {
        self.message.clone()
    }
    fn code(&self) -> Option<String> {
        Some(self.code.as_str().into())
    }
    fn props(&self) -> Map<String, Value> {
        Map::from_iter(self.status.map(|status| ("status".to_owned(), status.into())))
    }
}

const READ_ONLY_MESSAGE: &str = "Agent tool settings are read-only until agent-tools.json is fixed and Orquester restarts, so this approval cannot be saved. Approve without a grant, or deny.";

/// What [`ToolApprovalHooks::commit_approval`] answers: the grant the answer created, if any.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ToolApprovalCommit {
    pub grant_id: Option<String>,
    pub grant_scope: Option<ToolApprovalGrantScope>,
}

/// What the opener does around an answer (the approval port: grants).
#[derive(Clone, Default)]
pub struct ToolApprovalHooks {
    /// Resolves true once the call's result reached the host; false when dropped (→ `not_delivered`).
    pub delivered: Option<Promise<bool>>,
    /// Async checks on an approval before it takes effect (e.g. the caller is still `full-access` for a grant). A
    /// [`ToolApprovalAnswerRefusal`] refuses the answer; the card stays pending.
    pub prepare_approval: Option<Rc<dyn Fn(ToolApprovalAnswer) -> LocalBoxFuture<'static, rt::Result<()>>>>,
    /// The approval's side effects, synchronous and run only once the card is known to be settling (a grant planned).
    pub commit_approval: Option<Rc<dyn Fn(&ToolApprovalAnswer) -> rt::Result<ToolApprovalCommit>>>,
    /// A denial's side effects, if any. A failure is logged by name.
    pub on_denied: Option<Rc<dyn Fn(&ToolApprovalAnswer) -> rt::Result<()>>>,
}

/// A [`ToolApprovalClock`]'s own timer handle.
pub type ToolApprovalTimer = Rc<dyn Any>;

/// The registry's timer source: injected so tests drive the deadline without sleeping.
pub trait ToolApprovalClock {
    fn now(&self) -> i64;
    fn set_timer(&self, f: Box<dyn FnOnce()>, ms: i64) -> ToolApprovalTimer;
    fn clear_timer(&self, handle: &ToolApprovalTimer);
}

/// `Date.now` and an unref'd `setTimeout`.
#[derive(Clone, Copy, Debug, Default)]
pub struct SystemApprovalClock;
impl ToolApprovalClock for SystemApprovalClock {
    fn now(&self) -> i64 {
        time::now_ms()
    }
    fn set_timer(&self, f: Box<dyn FnOnce()>, ms: i64) -> ToolApprovalTimer {
        Rc::new(time::set_timeout(ms, f).unref())
    }
    fn clear_timer(&self, handle: &ToolApprovalTimer) {
        if let Some(timer) = handle.downcast_ref::<Timer>() {
            timer.clear();
        }
    }
}
/// The registry's clock unless one is injected.
pub const SYSTEM_APPROVAL_CLOCK: SystemApprovalClock = SystemApprovalClock;

/// What [`ToolApprovalRegistry::new`] takes.
#[derive(Clone)]
pub struct ToolApprovalRegistryOptions {
    /// Publish one bus event (`sessions` channel, `TOOL_APPROVAL_EVENT_TYPE`). Never carries a value.
    pub publish: Rc<dyn Fn(AgentChatToolApprovalEventPayload)>,
    /// A thread's pending set changed (its attention and push follow).
    pub on_change: Option<Rc<dyn Fn(&str)>>,
    /// One line per decision (default `console.log`). Never arguments, previews or values.
    pub log: Option<Rc<dyn Fn(&str)>>,
    /// Default [`SYSTEM_APPROVAL_CLOCK`].
    pub clock: Option<Rc<dyn ToolApprovalClock>>,
    /// Default `ADMIN_APPROVAL_TIMEOUT_MS`.
    pub timeout_ms: Option<i64>,
    /// Default `ta_<uuid>`.
    pub new_id: Option<Rc<dyn Fn() -> String>>,
    /// Where the ids of open cards are journaled so a crash resolves them as `cancelled` at the next boot. Absent: no journal
    /// (tests).
    pub journal_file: Option<String>,
    /// Only `warn` and `error` are used.
    pub logger: Option<Rc<dyn Logger>>,
}
impl ToolApprovalRegistryOptions {
    /// `{ publish }`.
    pub fn new(publish: impl Fn(AgentChatToolApprovalEventPayload) + 'static) -> Self {
        Self {
            publish: Rc::new(publish),
            on_change: None,
            log: None,
            clock: None,
            timeout_ms: None,
            new_id: None,
            journal_file: None,
            logger: None,
        }
    }
}

/// One card that waits.
struct Pending {
    summary: ToolApprovalSummary,
    /// The whole sanitised preview.
    sections: Vec<ApprovalPreviewSection>,
    hooks: ToolApprovalHooks,
    /// An answer is being prepared: a second answer is 409, the deadline and signal still win.
    answering: Cell<bool>,
    /// `(outcome, log_extra)`; false when the card had already settled.
    settle: Rc<dyn Fn(ApprovalOutcome, Option<&str>) -> bool>,
}

/// An answered, expired or cancelled card.
struct ClosedCard {
    thread_id: String,
    closed_at: i64,
}

/// How long a closed card's id is remembered so a late answer reads 409, not 404.
const CLOSED_MEMORY_MS: i64 = 2 * 60 * 60 * 1000;
const CLOSED_MEMORY_MAX: usize = 2_000;

/// The `ok: false` case of a [`ToolApprovalAnswerResult`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolApprovalAnswerFailure {
    pub status: i64,
    pub code: ToolApprovalErrorCode,
    pub message: String,
}

/// `{ ok: true, response }` or `{ ok: false, status, code, message }`.
pub type ToolApprovalAnswerResult = Result<ToolApprovalAnswerResponse, ToolApprovalAnswerFailure>;

/// An entry of [`ToolApprovalRegistry::pending_titles`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingToolApprovalTitle {
    pub approval_id: String,
    pub title: String,
}

// --- The registry ---

/// Every pending approval card of this daemon.
pub struct ToolApprovalRegistry {
    me: Weak<Self>,
    opts: ToolApprovalRegistryOptions,
    clock: Rc<dyn ToolApprovalClock>,
    pending: RefCell<IndexMap<String, Rc<Pending>>>,
    /// By approval id, bounded.
    closed: RefCell<IndexMap<String, ClosedCard>>,
    /// The journal's writes, one after another.
    journal_writes: RefCell<Promise<()>>,
    /// Set by [`Self::shutdown`]: no card opens after it (a late request is cancelled "restarting").
    stopped: Cell<bool>,
}

impl ToolApprovalRegistry {
    pub fn new(opts: ToolApprovalRegistryOptions) -> Rc<Self> {
        let clock = opts.clock.clone().unwrap_or_else(|| Rc::new(SYSTEM_APPROVAL_CLOCK));
        Rc::new_cyclic(|me| Self {
            me: me.clone(),
            opts,
            clock,
            pending: RefCell::default(),
            closed: RefCell::default(),
            journal_writes: RefCell::new(Promise::resolved(())),
            stopped: Cell::new(false),
        })
    }

    /// Open a card and wait for its answer, the deadline, or `signal`. The card is open when this returns, awaited or not. Fails
    /// only when the card cannot be shown at all (too many cards in the chat → `TOOL_APPROVAL_LIMIT`; a preview over the 1 MiB cap
    /// → `PREVIEW_TOO_LARGE`; an unreadable card), with a `ToolError`. The approved outcome carries the card's secret values for
    /// the one waiting call.
    pub fn open(&self, input: ToolApprovalOpenInput, signal: AbortSignal, hooks: ToolApprovalHooks) -> Promise<rt::Result<ApprovalOutcome>> {
        todo!()
    }

    /// The thread's pending cards (summaries), oldest first.
    pub fn list(&self, thread_id: &str) -> Vec<ToolApprovalSummary> {
        todo!()
    }

    /// One pending card with its WHOLE preview, or `None`.
    pub fn detail(&self, thread_id: &str, approval_id: &str) -> Option<ToolApprovalSummary> {
        todo!()
    }

    /// The thread's pending cards as the attention summary needs them: id and title.
    pub fn pending_titles(&self, thread_id: &str) -> Vec<PendingToolApprovalTitle> {
        todo!()
    }

    /// Whether a card is still pending.
    pub fn is_pending(&self, approval_id: &str) -> bool {
        self.pending.borrow().contains_key(approval_id)
    }

    /// Answer one card with the request's body (`Value::Null` when it had none): validated against the card (`grant ∈
    /// grant_options`, every secret field, the reason sanitised). Starts at the call. 404 when the card is unknown (never existed,
    /// or dropped by a restart); 409 `APPROVAL_NOT_PENDING` when it already ended or another answer is being applied; 400 for a
    /// malformed answer. Never echoes a value.
    pub fn answer(&self, thread_id: &str, approval_id: &str, body: &Value) -> Promise<ToolApprovalAnswerResult> {
        todo!()
    }

    /// End every pending card of a thread (its tab closed): `cancelled`.
    pub fn cancel_thread(&self, thread_id: &str) {
        todo!()
    }

    /// End every pending card (daemon shutdown): `cancelled`, at the call; resolves once the journal is flushed.
    pub fn shutdown(&self) -> Promise<()> {
        todo!()
    }

    /// Boot: every card the journal says was open when the daemon last stopped is resolved as `cancelled` (a `closed` event and a
    /// log line each) and the journal is cleared. An answer to one is then 404 (the card is gone), never an approval. Starts at
    /// the call and never fails.
    pub fn recover(&self) -> Promise<()> {
        todo!()
    }
}

// --- Routes ---

/// An answer carries a decision, a reason and up to a few secret values: anything bigger is refused unread.
const ANSWER_BODY_LIMIT: i64 = 256 * 1024;

/// The request's server-stamped principal (the `on_request` hook's `principal`); none = the user.
pub fn request_principal(request: &Request) -> CallerPrincipal {
    request.get::<CallerPrincipal>("principal").unwrap_or_default()
}

/// What [`register_tool_approval_routes`] needs.
#[derive(Clone)]
pub struct ToolApprovalRouteDeps {
    pub registry: Rc<ToolApprovalRegistry>,
    /// True when the id is a chat session this daemon knows.
    pub is_chat_session: Rc<dyn Fn(&str) -> bool>,
}

/// `GET /api/sessions/:id/tool-approvals`, `GET`/`POST …/:approvalId`, on both transports. Answers only from a person: an agent or
/// external principal is refused 403 `PERMISSION_DENIED`.
pub fn register_tool_approval_routes(app: &Fastify, deps: ToolApprovalRouteDeps) {
    todo!()
}
