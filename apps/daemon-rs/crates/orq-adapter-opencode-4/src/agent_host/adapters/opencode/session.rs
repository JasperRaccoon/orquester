//! Port of apps/daemon/src/agent-host/adapters/opencode/session.ts
//!
//! Agent host: one OpenCode thread session (spec §4.1, §4.5 OpenCode).
//!
//! Ported from T3 Code (MIT): `apps/server/src/provider/Layers/OpenCodeAdapter.ts`: session create/resume/fork, `promptAsync`, the three
//! completion machines, the permission/question round-trips, interrupt with descendant abort, native compaction and the fork-based rollback.
//!
//! What lives here and not in `normalize.rs`: everything that needs I/O or a deadline. The normaliser decodes a frame and hands back
//! **signals**; this is what polls `GET /session/status`, replies to a permission, walks a session's children, and kills a wedged turn.
//!
//! **State.** [`OpenCodeThreadSession::state`] is the normaliser's `RefCell`: borrow it, call one function, take the result, drop the borrow,
//! and only then emit, call `on_closed`, or await; [`OpenCodeThreadSessionDeps::emit`] may call straight back into the session. An admission, a
//! reconciliation or a cancellation is the current one by `Rc::ptr_eq`, as TS compares object identity.
//!
//! **Lifetime.** The pump and every background judge hold the session strongly, and [`OpenCodeThreadSession::stop`] ends them all: a session is
//! let go of by stopping it (or by [`OpenCodeThreadSession::detach_for_recycle`]), never by dropping it.
use indexmap::IndexMap;
use orq_adapter_codex_3::agent_host::adapters::opencode::state::OpenCodeSessionState;
use orq_adapter_opencode_1::agent_host::adapters::opencode::http::OpenCodeClient;
use orq_adapter_opencode_1::agent_host::adapters::opencode::normalize::has_live_child_agents;
use orq_adapter_opencode_1::agent_host::adapters::opencode::session_tools::OpenCodeSessionToolsLaunch;
use orq_adapter_opencode_3::agent_host::adapters::opencode::server::OpenCodeServerHandle;
use orq_agent_host_boxes_1::agent_host::adapter::{AdapterContext, ApprovalResponseOptions, RollbackTarget, SendTurnInput, SendTurnResult};
use orq_api_agent_chat_13::api_pkg::agent_chat::{ApprovalDecision, ModelSelection, ProviderSession, RuntimeEvent, RuntimeMode, ThreadSnapshot};
use orq_github_links_1::agent_host::adapters::opencode::util::Mutex;
use rt::abort::AbortController;
use rt::{Deferred, Promise, Result};
use serde::Serialize;
use serde_json::{Map, Value};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

// --- Constants §4.5 pins ---

/// The cursor shape; a wrong version or empty id means "no resume", never an error.
const OPENCODE_RESUME_VERSION: i64 = 1;
/// `POST /session/{id}/summarize` is bounded at ten minutes.
const COMPACTION_TIMEOUT_MS: i64 = 10 * 60_000;
/// The event stream must connect within this window after the session opens.
const FIRST_CONNECTION_TIMEOUT_MS: i64 = 10_000;
/// Machine (3) hard-fails after this many attempts.
const ADMISSION_MAX_ATTEMPTS: i64 = 5;
/// Ancestry retries for a terminal request frame.
const ANCESTRY_TERMINAL_MAX_ATTEMPTS: i64 = 5;
/// Ancestry retries for an `*.asked` frame. T3 retries these forever, which is safe only with a per-thread server; ours is per project, so a
/// co-tenant thread's ask would otherwise poll for the session's whole life (§3.2).
const ANCESTRY_ASKED_MAX_ATTEMPTS: i64 = 12;
/// OpenCode ingests the four image mimes, `text/*` and PDF natively (under the cap below, judged on the size the host STAT'd and stamped on the
/// ref); anything else rides as a path line in the text (`attachment_lines.rs`).
const NATIVE_IMAGE_MIMES: [&str; 4] = ["image/png", "image/jpeg", "image/gif", "image/webp"];
const NATIVE_FILE_PART_MAX_BYTES: i64 = 20 * 1024 * 1024;

/// What a thread resumes from: a binding's `resume_cursor`. Serialised as it is persisted.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OpenCodeResumeCursor {
    /// Always 1.
    pub schema_version: i64,
    /// The upstream `ses_…` id.
    pub session_id: String,
    /// Original turn id and its current message id after a rewind.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub forked_message_ids: Option<Vec<(String, String)>>,
}
impl OpenCodeResumeCursor {
    /// The cursor of a session no rewind has forked.
    pub fn new(session_id: impl Into<String>) -> Self {
        Self { schema_version: OPENCODE_RESUME_VERSION, session_id: session_id.into(), forked_message_ids: None }
    }
    /// The JSON a [`ProviderSession`] and a binding carry.
    pub fn to_value(&self) -> Value {
        rt::json::to_value(self)
    }
}

/// A stored cursor read back. `None` (no resume) for another shape, another version or a blank session id; the id is trimmed, and a forked pair
/// that is not two non-empty strings is dropped.
pub fn parse_open_code_resume(raw: Option<&Value>) -> Option<OpenCodeResumeCursor> {
    todo!()
}

// --- The session ---

/// What a session calls out to.
#[derive(Clone)]
pub struct OpenCodeThreadSessionDeps {
    pub ctx: AdapterContext,
    /// Called with no borrow held: it may call back into the session.
    pub emit: Rc<dyn Fn(RuntimeEvent)>,
    /// `(thread_id)`, called exactly once: after `session.exited` has been emitted, or, for a server recycle
    /// ([`OpenCodeThreadSession::detach_for_recycle`]), when the idle session is let go of with no exit at all.
    pub on_closed: Rc<dyn Fn(&str)>,
}

/// [`OpenCodeThreadSession::start`]'s input. No `Debug`: `session_tools` holds a credential.
#[derive(Clone)]
pub struct StartOpenCodeSessionInput {
    pub thread_id: String,
    pub cwd: String,
    pub title: Option<String>,
    pub model_selection: ModelSelection,
    pub runtime_mode: RuntimeMode,
    pub resume_cursor: Option<Value>,
    /// Fail rather than fall back to a fresh or a forked session.
    pub require_resume: bool,
    /// `provider/model` → `limit.context` off the server's catalogue (§7.6). Passed whole rather than as the one resolved number so an in-session
    /// model switch re-points the meter's denominator without another HTTP read.
    pub context_limits: Option<Rc<IndexMap<String, i64>>>,
    /// Released by the session when it stops. A failed [`OpenCodeThreadSession::start`] leaves it to the caller unless the session had already
    /// been made; a second release does nothing.
    pub server: Rc<OpenCodeServerHandle>,
    /// The thread's own session-tool server (design 2026-10-14 §1.2), present only when a toolkit is registered and its credential was issued
    /// (`session_tools.rs`).
    pub session_tools: Option<OpenCodeSessionToolsLaunch>,
    /// The host has session tools at all: the ruleset hides every thread's session-tool servers even when this thread got none of its own.
    pub isolate_session_tools: bool,
    /// MCP servers this thread's session denies (§12.1), with or without its own grant. `None`: `session_tools`' own list.
    pub denied_mcp_servers: Option<Vec<String>>,
}
impl StartOpenCodeSessionInput {
    /// The required fields; everything else absent.
    pub fn new(
        thread_id: impl Into<String>,
        cwd: impl Into<String>,
        model_selection: ModelSelection,
        runtime_mode: RuntimeMode,
        server: Rc<OpenCodeServerHandle>,
    ) -> Self {
        Self {
            thread_id: thread_id.into(),
            cwd: cwd.into(),
            title: None,
            model_selection,
            runtime_mode,
            resume_cursor: None,
            require_resume: false,
            context_limits: None,
            server,
            session_tools: None,
            isolate_session_tools: false,
            denied_mcp_servers: None,
        }
    }
}

/// [`OpenCodeThreadSession::stop`]'s input.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpenCodeStopInput {
    /// What the exit, and the turn it ends, say.
    pub reason: String,
    /// The host stops it, rather than the server dying: `stopped`, a graceful exit, and the upstream runs aborted.
    pub host_initiated: bool,
}
impl OpenCodeStopInput {
    /// `{ reason, hostInitiated }`.
    pub fn new(reason: impl Into<String>, host_initiated: bool) -> Self {
        Self { reason: reason.into(), host_initiated }
    }
}

/// [`OpenCodeThreadSession::fork_source`]'s answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpenCodeForkSource {
    /// The upstream session the thread points at now.
    pub session_id: String,
    /// The asked turn's message in it.
    pub message_id: Option<String>,
}

/// One thread's session on a shared `opencode serve`. Made by [`Self::start`].
///
/// A call that answers a [`Promise`] has started when it returns, and runs to its end whether or not the promise is awaited.
pub struct OpenCodeThreadSession {
    /// What the normaliser folds frames into. Borrow it for one step only (see the module's "State").
    pub state: RefCell<OpenCodeSessionState>,
    deps: OpenCodeThreadSessionDeps,
    server: Rc<OpenCodeServerHandle>,
    client: OpenCodeClient,
    record: RefCell<ProviderSession>,
    prompt_lock: Mutex,
    pump_abort: AbortController,
    first_connection: Deferred<()>,
    /// Resolves once the stop runs, so shared-promise listeners can detach.
    closed_deferred: Deferred<()>,
    ancestry_attempts: RefCell<IndexMap<String, i64>>,
    /// The interrupts under way (`as_interrupt`), each settling when it ends; compared with `Promise::ptr_eq`.
    interrupt_flights: RefCell<Vec<Promise<()>>>,
    /// The descendant aborts under way that the end of a Stop whose abort request failed sent (`end_failed_stop_turn`), each settling when it
    /// ends. That end closes the children first and aborts them after, outside `as_interrupt`, so a judge waits for these too
    /// (`aborts_settled`).
    descendant_aborts: RefCell<Vec<Promise<()>>>,
    /// How many interrupts have begun, the descendant abort a failed Stop's end sends counted as one. A judge compares it across its reads: one
    /// that began, and maybe already ended, while the server answered may have ended what was asked about, so that answer is stale.
    interrupts_begun: Cell<i64>,
    pump_connections: Cell<i64>,
    closed: Cell<bool>,
    closing: RefCell<Option<Promise<()>>>,
    last_model_slug: RefCell<String>,
    context_limits: Rc<IndexMap<String, i64>>,
    /// A message id the fold may still name → the id that message carries in the session this thread points at now. A rollback fork re-mints every
    /// message id (fixtures README observation 17) while the fold keeps the ids it saw, so a later rewind to a turn an earlier one kept must be
    /// translated. Filled by `remember_fork` and restored with the cursor.
    forked_message_ids: RefCell<IndexMap<String, String>>,
    /// The thread's session-tool server, revoked when this session ends.
    session_tools: Option<OpenCodeSessionToolsLaunch>,
    /// Every ruleset this session sends carries the session-tool isolation rules.
    isolate_session_tools: bool,
    /// The denied servers whose `<name>_*` rule every ruleset carries (`resolve_open_code_denials`).
    denied_rules: RefCell<Vec<String>>,
    /// Every MCP server this thread denies (§12.1): disconnected again at every turn start.
    denied_servers: Vec<String>,
}

impl OpenCodeThreadSession {
    // --- lifecycle ---

    /// Open the thread's session and its event stream; answers once the stream is connected and the session `ready`.
    ///
    /// Resume re-adopts the upstream session id. Same directory: reuse in place **and re-assert the ruleset** (a runtime-mode change would
    /// otherwise leave the session on its original permissions); different directory: fork into the requested one, which preserves history. Only a
    /// **structurally confirmed 404** falls through to a fresh session (§4.5), and with `require_resume` nothing does.
    pub fn start(deps: OpenCodeThreadSessionDeps, input: StartOpenCodeSessionInput) -> Promise<Result<Rc<Self>>> {
        todo!()
    }

    /// Settles when this session stops, whatever the reason.
    pub fn closed_signal(&self) -> Promise<()> {
        self.closed_deferred.promise()
    }

    /// The session's record as it is now.
    pub fn session(&self) -> ProviderSession {
        self.record.borrow().clone()
    }

    /// The upstream `ses_…` id; a rollback re-points it.
    pub fn session_id(&self) -> String {
        self.state.borrow().open_code_session_id.clone()
    }

    /// What a later start resumes from.
    pub fn resume_cursor(&self) -> OpenCodeResumeCursor {
        let forked = self.forked_message_ids.borrow();
        OpenCodeResumeCursor {
            forked_message_ids: (!forked.is_empty()).then(|| forked.iter().map(|(from, to)| (from.clone(), to.clone())).collect()),
            ..OpenCodeResumeCursor::new(self.session_id())
        }
    }

    /// Whether any subagent is still live: §6.4's `background_liveness` input.
    pub fn has_live_subagents(&self) -> bool {
        has_live_child_agents(&self.state.borrow())
    }

    /// Agent profile §4.8: nothing runs on this thread: no turn, no prompt or compaction or rollback in progress, no run the server says is busy, no
    /// interrupt ending, no request waiting on the user, no live subagent (a background `task` can wake the parent later, which needs the
    /// stream). Only such a session may be let go of by a server recycle.
    pub fn is_idle_for_recycle(&self) -> bool {
        todo!()
    }

    /// Agent profile §4.8: let go of an IDLE session so its project's server can be recycled (the event stream closed, the server reference
    /// dropped, the adapter told through `on_closed`) WITHOUT `session.exited`.
    ///
    /// Deliberately silent: an exit would be ingested as `thread.session-set {status: "stopped"}` on every idle thread of the project, a change the
    /// user did not make, turning each tab to "Send a new message to continue". Nothing is lost by not saying it: there is no turn, request or task
    /// to settle (that is what idle means), and the resume cursor is untouched: it is the upstream `ses_…` id, which the next server serves from
    /// the same store. The thread is then exactly where a host restart leaves an idle thread: head `ready`, no live session, and the next turn's
    /// `ensure_session` starts one from the binding's cursor.
    ///
    /// Refuses (`false`) unless [`Self::is_idle_for_recycle`].
    pub fn detach_for_recycle(&self) -> bool {
        todo!()
    }

    // --- requests ---

    /// Answer a permission card. The card is settled even when the provider has already forgotten the request (an abort orphans it: fixtures README
    /// observation 11); any other failure leaves it open.
    pub fn respond_to_approval(self: &Rc<Self>, request_id: &str, decision: ApprovalDecision, options: ApprovalResponseOptions) -> Promise<Result<()>> {
        todo!()
    }

    /// Answer a question card; no `answers` at all rejects it (`/dismiss`). Settled as [`Self::respond_to_approval`] settles.
    pub fn respond_to_user_input(self: &Rc<Self>, request_id: &str, answers: Map<String, Value>) -> Promise<Result<()>> {
        todo!()
    }

    // --- turns ---

    /// Send a prompt, or dispatch the native command it names (§4.6.5(c)). While a turn is active this is a STEER: the prompt joins the running turn
    /// and its id is the answer's (§4.1). A new turn is named by the client-minted OpenCode id of the prompt that opens it. The answer's
    /// `resume_cursor` is always there.
    pub fn send_turn(self: &Rc<Self>, input: SendTurnInput) -> Promise<Result<SendTurnResult>> {
        todo!()
    }

    // --- interrupt and stop ---

    /// §4.5 Interrupt. `POST /session/{id}/abort` (10 s), **then** walk `GET /session/{id}/children` and abort every descendant, concurrency 8,
    /// cycle-guarded, 404s ignored. The acknowledgement arrives either as the HTTP reply *or* as a `session.error` carrying `MessageAbortedError`;
    /// fixture 06 shows the stream winning the race. Success emits **`turn.aborted`**, not `turn.completed`.
    ///
    /// Interrupt is **turn-scoped**: a Stop aimed at a turn that is no longer the active one is a no-op, so it cannot kill the next turn (§4.1). So is
    /// a second Stop of a turn already interrupted, unless the first one's abort failed before the stream said the run was over
    /// (`failed_stop_turn_id`): the turn is still running on our books, and a retry is how the user stops it. An abort whose request fails AFTER the
    /// stream said so (the run's idle came while it was pending, `deferred_idle`) ends the turn as any Stop does, and so does the run's end when it
    /// comes after the failure: its idle, or the server's status. A steer into that turn takes it back instead ([`Self::send_turn`]).
    pub fn interrupt_turn(self: &Rc<Self>, turn_id: Option<&str>) -> Promise<Result<()>> {
        todo!()
    }

    /// §3.1: before `session.exited` the adapter settles the in-flight turn, closes every request parked on this transport, and only then reports the
    /// exit. A running state never outlives its process. Idempotent: every call shares the first's promise, and its reason. Never fails.
    pub fn stop(self: &Rc<Self>, input: OpenCodeStopInput) -> Promise<()> {
        todo!()
    }

    // --- compaction, reads and rollback ---

    /// Native compaction, answered once its run has ended. The server does **not** refuse `summarize` during an active turn (fixtures README
    /// observation 16), it compacts anyway, so the refusal is a **client-side invariant with no server backstop**, enforced here: a user could
    /// otherwise compact the context out from under a running turn.
    pub fn compact(self: &Rc<Self>) -> Promise<Result<()>> {
        todo!()
    }

    /// The conversation as OpenCode's store has it.
    pub fn read_thread(self: &Rc<Self>) -> Promise<Result<ThreadSnapshot>> {
        todo!()
    }

    /// §4.5 "Rollback forks, deliberately not `session.revert`": native revert also rewrites workspace files, and this design keeps file restore out
    /// of a revert (§5.5). The fork is verified to have kept exactly the expected message count and errors otherwise, then the ruleset is re-applied
    /// and a new cursor minted.
    ///
    /// With `target` the cut starts at the turn the host NAMED and `num_turns` is not consulted. Every turn id the fold holds for this adapter is an
    /// OpenCode message id (a replayed turn's is its assistant message or a trailing unanswered prompt, a live turn's the prompt that opened it), so
    /// it is looked up in the message list itself, followed through this session's earlier rollback forks. A count cannot stand in for it: the
    /// snapshot has a turn per ASSISTANT message and a turn that ran tools writes several. An id that is not there is a refusal, never a guess.
    /// Without `target` (a caller that predates it) the cut is `turns[turns.len() - num_turns]`. Either way the fork lands on the user message that
    /// opens the boundary turn.
    pub fn rollback_thread(self: &Rc<Self>, num_turns: i64, target: Option<RollbackTarget>) -> Promise<Result<ThreadSnapshot>> {
        todo!()
    }

    /// Thread lineage (spec 2026-10-14 §6): what another thread's fork of this one needs: the upstream session the thread points at now, and a fold
    /// turn id as this session's own rewinds re-minted it (`forked_message_ids`).
    pub fn fork_source(&self, turn_id: Option<&str>) -> OpenCodeForkSource {
        let forked = self.forked_message_ids.borrow();
        OpenCodeForkSource {
            session_id: self.session_id(),
            message_id: turn_id.map(|turn_id| forked.get(turn_id).cloned().unwrap_or_else(|| turn_id.to_owned())),
        }
    }
}
