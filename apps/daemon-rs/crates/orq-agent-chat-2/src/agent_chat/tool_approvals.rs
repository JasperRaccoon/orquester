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
use fastify::{Fastify, Payload, Reply, Request, RouteOptions};
use indexmap::IndexMap;
use orq_api_5::api_pkg::{
    ApprovalFamily, ApprovalKind, ApprovalPreviewSection, ToolApprovalGrantScope, ToolApprovalRememberOption, ToolApprovalScope,
    ToolApprovalSecretField,
};
use orq_api_agent_chat_13::api_pkg::agent_chat::principal::CallerPrincipal;
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    ADMIN_APPROVAL_TIMEOUT_MS, AgentChatToolApprovalEventPayload, ApprovalPreviewSummary, MAX_PENDING_TOOL_APPROVALS_PER_THREAD,
    TOOL_APPROVAL_FULL_PREVIEW_MAX_BYTES, TOOL_APPROVAL_LIMIT, TOOL_APPROVAL_REASON_MAX_CHARS, ToolApprovalAnswer,
    ToolApprovalAnswerOutcome, ToolApprovalAnswerResponse, ToolApprovalClosed, ToolApprovalDecision, ToolApprovalDetailResponse,
    ToolApprovalErrorCode, ToolApprovalListResponse, ToolApprovalOutcome, ToolApprovalSummary, agent_chat_routes, approval_preview_bytes,
    parse_tool_approval_summary, summarize_approval_preview, validate_tool_approval_answer,
};
use orq_mcp_1::mcp::errors::ToolError;
use orq_mcp_catalog_1::mcp::catalog::contract::{ApprovalCancelReason, ApprovalOutcome, ApprovedOutcome};
use orq_root_1::agent_hooks::{WriteFileAtomicOptions, write_file_atomic};
use rt::abort::AbortSignal;
use rt::console::Logger;
use rt::intl::locale_compare;
use rt::promise::Deferred;
use rt::time::{self, Timer};
use rt::{Error, ErrorClass, LocalBoxFuture, Promise, fs, json, str16};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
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
    fn own_keys(&self) -> &'static [&'static str] {
        &["code", "status", "name"]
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
        let approval_id = self.opts.new_id.as_ref().map_or_else(|| format!("ta_{}", rt::crypto::random_uuid()), |new_id| new_id());
        let refuse = |code: &str, message: String| Promise::resolved(Err(ToolError::new(code, message).into()));
        if signal.aborted() {
            self.decision_log(&input, &approval_id, ToolApprovalOutcome::Cancelled, Some("before the card opened"));
            return Promise::resolved(Ok(cancelled(&approval_id, ApprovalCancelReason::Aborted)));
        }
        if self.stopped.get() {
            // A call that reached the port while Orquester stops: never a card nobody can answer.
            self.decision_log(&input, &approval_id, ToolApprovalOutcome::Cancelled, Some("Orquester is restarting"));
            return Promise::resolved(Ok(cancelled(&approval_id, ApprovalCancelReason::Restarting)));
        }
        if self.list(&input.thread_id).len() >= MAX_PENDING_TOOL_APPROVALS_PER_THREAD {
            return refuse(
                TOOL_APPROVAL_LIMIT,
                format!(
                    "{MAX_PENDING_TOOL_APPROVALS_PER_THREAD} approval cards are already waiting for the user in this chat; wait for them to be answered, and batch related changes into one call."
                ),
            );
        }
        if approval_preview_bytes(&input.sections) > TOOL_APPROVAL_FULL_PREVIEW_MAX_BYTES {
            return refuse("PREVIEW_TOO_LARGE", "This change's preview is over 1 MiB: split the change into smaller calls.".into());
        }
        let now_ms = self.clock.now();
        let timeout_ms = self.opts.timeout_ms.unwrap_or(ADMIN_APPROVAL_TIMEOUT_MS);
        let card = ToolApprovalSummary {
            approval_id: approval_id.clone(),
            thread_id: input.thread_id,
            tool: input.tool,
            kind: input.kind,
            family: input.family,
            title: input.title,
            scope: input.scope,
            reason: input.reason,
            sections: input.sections,
            full_preview: false,
            secret_fields: input.secret_fields,
            grant_options: input.grant_options,
            remember_option: input.remember_option,
            requested_at: rt::date::iso(now_ms),
            expires_at: rt::date::iso(now_ms + timeout_ms),
        };
        let Some(full) = parse_tool_approval_summary(&json::to_value(&card)).and_then(|card| card.into_known()) else {
            return refuse("INVALID_ARGUMENT", "The approval card could not be composed.".into());
        };
        let ApprovalPreviewSummary { sections, full_preview } = summarize_approval_preview(&full.sections, None);
        let full_sections = full.sections.clone();
        let reason = full.reason.as_deref().map(|reason| str16::slice(reason, 0, TOOL_APPROVAL_REASON_MAX_CHARS as i64).into_owned());
        let summary = ToolApprovalSummary { reason, sections, full_preview, ..full };

        let answer = Deferred::<rt::Result<ApprovalOutcome>>::new();
        let settled = Cell::new(false);
        let timer: Rc<RefCell<Option<ToolApprovalTimer>>> = Rc::default();
        let on_abort = Rc::new(Cell::new(None));
        let settle = {
            let (me, clock, signal, summary) = (self.me.clone(), self.clock.clone(), signal.clone(), summary.clone());
            let (answer, timer, on_abort, delivered) = (answer.clone(), timer.clone(), on_abort.clone(), hooks.delivered.clone());
            Rc::new(move |outcome: ApprovalOutcome, log_extra: Option<&str>| {
                if settled.replace(true) {
                    return false;
                }
                if let Some(timer) = timer.take() {
                    clock.clear_timer(&timer);
                }
                if let Some(id) = on_abort.take() {
                    signal.off(id);
                }
                let (id, thread_id, ended) = (&summary.approval_id, &summary.thread_id, outcome.outcome());
                let me = me.upgrade();
                if let Some(me) = &me {
                    me.pending.borrow_mut().shift_remove(id);
                    me.remember(id, thread_id);
                    me.publish_closed(thread_id, id, ended);
                    me.decision_log(&summary, id, ended, log_extra);
                    me.changed(thread_id);
                    me.journal();
                }
                // The secrets (on an approval) leave here, once, into the call that waits.
                answer.resolve(Ok(outcome));
                if let (Some(me), ToolApprovalOutcome::Approved) = (me, ended) {
                    me.watch_delivery(&summary, delivered.clone());
                }
                true
            })
        };
        let entry =
            Rc::new(Pending { summary: summary.clone(), sections: full_sections, hooks, answering: Cell::new(false), settle: settle.clone() });
        self.pending.borrow_mut().insert(approval_id.clone(), entry);
        let deadline = {
            let (settle, approval_id) = (settle.clone(), approval_id.clone());
            let expire = move || {
                settle(ApprovalOutcome::TimedOut { approval_id }, None);
            };
            self.clock.set_timer(Box::new(expire), timeout_ms)
        };
        *timer.borrow_mut() = Some(deadline);
        on_abort.set(Some(signal.on_abort(move |_| {
            settle(cancelled(&approval_id, ApprovalCancelReason::Aborted), Some("the call was cancelled"));
        })));
        let thread_id = summary.thread_id.clone();
        (self.opts.publish)(AgentChatToolApprovalEventPayload { thread_id: thread_id.clone(), opened: Some(summary), closed: None });
        self.changed(&thread_id);
        self.journal();
        answer.promise()
    }

    /// The thread's pending cards (summaries), oldest first.
    pub fn list(&self, thread_id: &str) -> Vec<ToolApprovalSummary> {
        let mut list: Vec<ToolApprovalSummary> =
            self.pending.borrow().values().map(|entry| &entry.summary).filter(|summary| summary.thread_id == thread_id).cloned().collect();
        rt::sort::sort_by(&mut list, |a, b| {
            locale_compare(&a.requested_at, &b.requested_at).then_with(|| locale_compare(&a.approval_id, &b.approval_id))
        });
        list
    }

    /// One pending card with its WHOLE preview, or `None`.
    pub fn detail(&self, thread_id: &str, approval_id: &str) -> Option<ToolApprovalSummary> {
        let entry = self.pending_in(thread_id, approval_id)?;
        Some(ToolApprovalSummary { sections: entry.sections.clone(), full_preview: false, ..entry.summary.clone() })
    }

    fn pending_in(&self, thread_id: &str, approval_id: &str) -> Option<Rc<Pending>> {
        self.pending.borrow().get(approval_id).filter(|entry| entry.summary.thread_id == thread_id).cloned()
    }

    /// The thread's pending cards as the attention summary needs them: id and title.
    pub fn pending_titles(&self, thread_id: &str) -> Vec<PendingToolApprovalTitle> {
        self.list(thread_id).into_iter().map(|card| PendingToolApprovalTitle { approval_id: card.approval_id, title: card.title }).collect()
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
        let refuse = |status: i64, code: ToolApprovalErrorCode, message: &str| Promise::resolved(Err(failure(status, code, message)));
        let Some(entry) = self.pending_in(thread_id, approval_id) else {
            if self.closed.borrow().get(approval_id).is_some_and(|closed| closed.thread_id == thread_id) {
                let message = "This card is no longer pending: it was answered, it expired, or the agent stopped waiting.";
                return refuse(409, ToolApprovalErrorCode::ApprovalNotPending, message);
            }
            let message = "No such approval card (it may have ended when Orquester restarted).";
            return refuse(404, ToolApprovalErrorCode::ApprovalNotFound, message);
        };
        if entry.answering.get() {
            return refuse(409, ToolApprovalErrorCode::ApprovalNotPending, "Another answer to this card is being applied.");
        }
        let answer = match validate_tool_approval_answer(body, &entry.summary) {
            Ok(answer) => answer,
            Err(message) => return refuse(400, ToolApprovalErrorCode::InvalidArgument, &message),
        };
        let approval_id = approval_id.to_owned();
        if answer.decision == ToolApprovalDecision::Deny {
            let reason = answer.reason.clone().filter(|reason| !reason.is_empty());
            if !(entry.settle)(ApprovalOutcome::Denied { approval_id, reason }, None) {
                return Promise::resolved(Err(not_pending()));
            }
            if let Some(Err(error)) = entry.hooks.on_denied.as_ref().map(|on_denied| on_denied(&answer)) {
                self.log_error("tool-approvals: a denial's follow-up failed", &error);
            }
            let response = ToolApprovalAnswerResponse { ok: true, outcome: ToolApprovalAnswerOutcome::Denied, grant_id: None };
            return Promise::resolved(Ok(response));
        }
        entry.answering.set(true);
        let me = self.me.upgrade().expect("the registry is held by its caller");
        rt::spawn(async move { me.approve(&entry, answer).await })
    }

    async fn approve(&self, entry: &Pending, answer: ToolApprovalAnswer) -> ToolApprovalAnswerResult {
        let approval_id = entry.summary.approval_id.clone();
        let read_only = || Err(failure(503, ToolApprovalErrorCode::AgentToolsUnavailable, READ_ONLY_MESSAGE));
        let not_applied = || Err(failure(400, ToolApprovalErrorCode::InvalidArgument, "The approval could not be applied; try again."));
        let prepared = match &entry.hooks.prepare_approval {
            Some(prepare) => prepare(answer.clone()).await,
            None => {
                rt::promise::tick().await;
                Ok(())
            }
        };
        if let Err(error) = prepared {
            entry.answering.set(false);
            if let Some(refusal) = error.downcast_ref::<ToolApprovalAnswerRefusal>() {
                let status = refusal.status.unwrap_or(match refusal.code {
                    ToolApprovalErrorCode::ApprovalNotPending => 409,
                    ToolApprovalErrorCode::AgentToolsUnavailable => 503,
                    _ => 400,
                });
                return Err(failure(status, refusal.code, &refusal.message));
            }
            if is_unavailable(&error) {
                return read_only();
            }
            self.log_error("tool-approvals: preparing an approval failed", &error);
            return not_applied();
        }
        // The deadline or the signal may have won while the answer was prepared.
        if !self.is_pending(&approval_id) {
            return Err(not_pending());
        }
        let committed = match entry.hooks.commit_approval.as_ref().map(|commit| commit(&answer)) {
            None => ToolApprovalCommit::default(),
            Some(Ok(committed)) => committed,
            Some(Err(error)) => {
                entry.answering.set(false);
                if is_unavailable(&error) {
                    return read_only();
                }
                self.log_error("tool-approvals: applying an approval failed", &error);
                return not_applied();
            }
        };
        let ToolApprovalCommit { grant_id, grant_scope } = committed;
        let outcome = ApprovedOutcome {
            approval_id,
            grant_id: grant_id.clone(),
            grant_scope: grant_scope.filter(|_| grant_id.is_some()),
            // What the user chose (absent for approve-once): the executor tells an explicit grant from a create joining one.
            grant_chosen: answer.grant.filter(|_| grant_id.is_some()),
            commit_grant: None,
            secrets: answer.secrets,
            remember: answer.remember,
        };
        let log_extra = match answer.grant {
            Some(grant) => Some(format!("grant={grant}")),
            None => answer.remember.then(|| "remember".to_owned()),
        };
        (entry.settle)(outcome.into(), log_extra.as_deref());
        Ok(ToolApprovalAnswerResponse { ok: true, outcome: ToolApprovalAnswerOutcome::Approved, grant_id })
    }

    /// End every pending card of a thread (its tab closed): `cancelled`.
    pub fn cancel_thread(&self, thread_id: &str) {
        for entry in self.all_pending() {
            if entry.summary.thread_id == thread_id {
                (entry.settle)(cancelled(&entry.summary.approval_id, ApprovalCancelReason::Closed), Some("chat closed"));
            }
        }
    }

    fn all_pending(&self) -> Vec<Rc<Pending>> {
        self.pending.borrow().values().cloned().collect()
    }

    /// End every pending card (daemon shutdown): `cancelled`, at the call; resolves once the journal is flushed.
    pub fn shutdown(&self) -> Promise<()> {
        self.stopped.set(true);
        for entry in self.all_pending() {
            (entry.settle)(cancelled(&entry.summary.approval_id, ApprovalCancelReason::Restarting), Some("Orquester is restarting"));
        }
        self.journal_writes.borrow().clone()
    }

    /// Boot: every card the journal says was open when the daemon last stopped is resolved as `cancelled` (a `closed` event and a
    /// log line each) and the journal is cleared. An answer to one is then 404 (the card is gone), never an approval. Starts at
    /// the call and never fails.
    pub fn recover(&self) -> Promise<()> {
        let (Some(me), Some(file)) = (self.me.upgrade(), self.opts.journal_file.clone()) else { return Promise::resolved(()) };
        rt::spawn(async move {
            let read = fs::read_file_to_string(&file).await.and_then(|text| json::parse(&text));
            let entries: Vec<JournalEntry> = match read {
                Ok(raw) => raw.get("open").and_then(Value::as_array).into_iter().flatten().filter_map(JournalEntry::read).collect(),
                Err(error) => {
                    if let (Some(logger), true) = (&me.opts.logger, error.code() != Some("ENOENT")) {
                        let what = "tool-approvals: the open-card journal could not be read; starting with none";
                        logger.warn(&format!("{what} {}", error_name(&error)));
                    }
                    Vec::new()
                }
            };
            for entry in entries {
                if me.is_pending(&entry.approval_id) {
                    continue;
                }
                // Not remembered: an answer to it is 404 like any card a restart dropped (spec §13).
                me.publish_closed(&entry.thread_id, &entry.approval_id, ToolApprovalOutcome::Cancelled);
                me.decision_log(&entry, &entry.approval_id, ToolApprovalOutcome::Cancelled, Some("Orquester restarted"));
            }
            me.journal();
            let writes = me.journal_writes.borrow().clone();
            writes.await;
        })
    }

    fn watch_delivery(&self, summary: &ToolApprovalSummary, delivered: Option<Promise<bool>>) {
        let (Some(me), Some(delivered)) = (self.me.upgrade(), delivered) else { return };
        let summary = summary.clone();
        rt::spawn(async move {
            if !delivered.await {
                let (id, outcome) = (&summary.approval_id, ToolApprovalOutcome::NotDelivered);
                me.publish_closed(&summary.thread_id, id, outcome);
                me.decision_log(&summary, id, outcome, Some("the call's result never reached the agent"));
            }
        })
        .detach();
    }

    fn remember(&self, approval_id: &str, thread_id: &str) {
        let now = self.clock.now();
        let mut closed = self.closed.borrow_mut();
        closed.insert(approval_id.to_owned(), ClosedCard { thread_id: thread_id.to_owned(), closed_at: now });
        while let Some((_, oldest)) = closed.first() {
            if closed.len() <= CLOSED_MEMORY_MAX && now - oldest.closed_at < CLOSED_MEMORY_MS {
                break;
            }
            closed.shift_remove_index(0);
        }
    }

    fn decision_log(&self, card: &dyn LoggedCard, approval_id: &str, outcome: ToolApprovalOutcome, extra: Option<&str>) {
        let [thread_id, tool, kind, family] = card.logged();
        let extra = extra.map(|extra| format!(" ({extra})")).unwrap_or_default();
        let line = format!(
            "[tool-approvals] thread={thread_id} approval={approval_id} tool={tool} kind={kind} family={family} outcome={outcome}{extra}"
        );
        match &self.opts.log {
            Some(log) => log(&line),
            None => rt::console::log(&line),
        }
    }

    fn changed(&self, thread_id: &str) {
        if let Some(on_change) = &self.opts.on_change {
            on_change(thread_id);
        }
    }

    fn publish_closed(&self, thread_id: &str, approval_id: &str, outcome: ToolApprovalOutcome) {
        let closed = ToolApprovalClosed { approval_id: approval_id.to_owned(), outcome };
        (self.opts.publish)(AgentChatToolApprovalEventPayload { thread_id: thread_id.to_owned(), opened: None, closed: Some(closed) });
    }

    fn log_error(&self, what: &str, error: &Error) {
        if let Some(logger) = &self.opts.logger {
            logger.error(&format!("{what} {}", error_name(error)));
        }
    }

    /// Rewrite the journal with the cards open NOW (serialized; each write reads the state when it runs).
    fn journal(&self) {
        let (Some(me), Some(file)) = (self.me.upgrade(), self.opts.journal_file.clone()) else { return };
        let previous = self.journal_writes.borrow().clone();
        let write = rt::spawn(async move {
            rt::promise::tick().await;
            previous.await;
            let open = me.all_pending().iter().map(|entry| JournalEntry::of(&entry.summary)).collect();
            let text = format!("{}\n", json::stringify_pretty(&Journal { version: 1, open }, 2));
            if let Err(error) = write_file_atomic(&file, &text, 0o600, true, WriteFileAtomicOptions::default()).await {
                me.log_error("tool-approvals: the open-card journal could not be written", &error);
            }
        });
        *self.journal_writes.borrow_mut() = write;
    }
}

/// A journal line: ids and kinds only.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct JournalEntry {
    approval_id: String,
    thread_id: String,
    tool: String,
    kind: String,
    family: String,
    requested_at: String,
}
impl JournalEntry {
    fn of(summary: &ToolApprovalSummary) -> Self {
        Self {
            approval_id: summary.approval_id.clone(),
            thread_id: summary.thread_id.clone(),
            tool: summary.tool.clone(),
            kind: summary.kind.to_string(),
            family: summary.family.to_string(),
            requested_at: summary.requested_at.clone(),
        }
    }
    /// An entry whose every field is a string of at most 512 characters.
    fn read(value: &Value) -> Option<Self> {
        // An array of six strings would deserialize too.
        let entry: Self = json::from_value(value.as_object()?.clone().into()).ok()?;
        let all = [&entry.approval_id, &entry.thread_id, &entry.tool, &entry.kind, &entry.family, &entry.requested_at];
        all.iter().all(|text| str16::len(text) <= 512).then_some(entry)
    }
}

/// The journal file.
#[derive(Serialize)]
struct Journal {
    version: i64,
    open: Vec<JournalEntry>,
}

/// What a decision's log line says of its card: `[thread, tool, kind, family]`.
trait LoggedCard {
    fn logged(&self) -> [&str; 4];
}
impl LoggedCard for ToolApprovalOpenInput {
    fn logged(&self) -> [&str; 4] {
        [&self.thread_id, &self.tool, self.kind.as_str(), self.family.as_str()]
    }
}
impl LoggedCard for ToolApprovalSummary {
    fn logged(&self) -> [&str; 4] {
        [&self.thread_id, &self.tool, self.kind.as_str(), self.family.as_str()]
    }
}
impl LoggedCard for JournalEntry {
    fn logged(&self) -> [&str; 4] {
        [&self.thread_id, &self.tool, &self.kind, &self.family]
    }
}

fn cancelled(approval_id: &str, reason: ApprovalCancelReason) -> ApprovalOutcome {
    ApprovalOutcome::Cancelled { approval_id: approval_id.to_owned(), reason: Some(reason) }
}
fn failure(status: i64, code: ToolApprovalErrorCode, message: &str) -> ToolApprovalAnswerFailure {
    ToolApprovalAnswerFailure { status, code, message: message.to_owned() }
}
fn not_pending() -> ToolApprovalAnswerFailure {
    failure(409, ToolApprovalErrorCode::ApprovalNotPending, "This card is no longer pending: the agent stopped waiting.")
}
/// A read-only store's refusal (the store fails with an `AgentToolsError` of status 503).
fn is_unavailable(error: &Error) -> bool {
    error.prop("status").is_some_and(|status| status.as_f64() == Some(503.0)) || error.code() == Some("AGENT_TOOLS_UNAVAILABLE")
}
/// An error's name and code only: messages can quote values.
fn error_name(error: &Error) -> String {
    match error.code().filter(|code| !code.is_empty()) {
        Some(code) => format!("{} {code}", error.name()),
        None => error.name().to_string(),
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
    const NO_THREAD: &str = "No chat session with that id.";
    let pattern = |path: String| rt::uri::decode_uri_component(&path).expect("a route path decodes");
    let deps = Rc::new(deps);
    {
        let deps = deps.clone();
        app.get(&pattern(agent_chat_routes::tool_approvals(":id")), move |request, reply| {
            let deps = deps.clone();
            async move {
                let id = request.param("id");
                if !(deps.is_chat_session)(id) {
                    return refuse(&reply, 404, ToolApprovalErrorCode::ThreadNotFound, NO_THREAD);
                }
                Ok(Payload::json(&ToolApprovalListResponse { approvals: deps.registry.list(&id) }))
            }
        });
    }
    {
        let deps = deps.clone();
        app.get(&pattern(agent_chat_routes::tool_approval(":id", ":approvalId")), move |request, reply| {
            let deps = deps.clone();
            async move {
                let (id, approval_id) = (request.param("id"), request.param("approvalId"));
                if !(deps.is_chat_session)(&id) {
                    return refuse(&reply, 404, ToolApprovalErrorCode::ThreadNotFound, NO_THREAD);
                }
                let Some(approval) = deps.registry.detail(&id, &approval_id) else {
                    return refuse(&reply, 404, ToolApprovalErrorCode::ApprovalNotFound, "No such pending approval card.");
                };
                Ok(Payload::json(&ToolApprovalDetailResponse { approval }))
            }
        });
    }
    let options = RouteOptions::body_limit(ANSWER_BODY_LIMIT);
    app.post_with(&pattern(agent_chat_routes::tool_approval(":id", ":approvalId")), options, move |request, reply| {
        let deps = deps.clone();
        async move {
            let (id, approval_id) = (request.param("id"), request.param("approvalId"));
            if !matches!(request_principal(&request), CallerPrincipal::User) {
                let message = "Only a person answers approval cards, on the card itself.";
                return refuse(&reply, 403, ToolApprovalErrorCode::PermissionDenied, message);
            }
            if !(deps.is_chat_session)(&id) {
                return refuse(&reply, 404, ToolApprovalErrorCode::ThreadNotFound, NO_THREAD);
            }
            let body = request.body_value().unwrap_or_default();
            match deps.registry.answer(&id, &approval_id, &body).await {
                Ok(response) => Ok(Payload::json(&response)),
                Err(failure) => refuse(&reply, failure.status, failure.code, &failure.message),
            }
        }
    });
}

fn refuse(reply: &Reply, status: i64, code: ToolApprovalErrorCode, message: &str) -> rt::Result<Payload> {
    reply.code(status).send_json(&json!({ "error": { "code": code, "message": message } }))
}

#[cfg(test)]
#[path = "tool_approvals_test.rs"]
mod tool_approvals_test;
