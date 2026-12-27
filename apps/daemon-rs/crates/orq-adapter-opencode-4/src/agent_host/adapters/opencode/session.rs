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
use indexmap::{IndexMap, IndexSet};
use orq_adapter_codex_3::agent_host::adapters::opencode::protocol::{
    OpenCodeMessageRole, OpenCodePermissionReply, OpenCodePermissionRequest, OpenCodeQuestion, OpenCodeQuestionRequest, OpenCodeRawEvent, OpenCodeSessionInfo, as_raw_event,
};
use orq_adapter_codex_3::agent_host::adapters::opencode::state::{
    CreateSessionStateInput, OpenCodeAdmissionIdle, OpenCodeCancellation, OpenCodeIdleReconciliation, OpenCodePromptAdmission, OpenCodeSessionState,
    claim_prompt, create_session_state, end_interruption, open_turn, repoint_session, take_turn_token_usage,
};
use orq_adapter_opencode_1::agent_host::adapters::opencode::http::{OpenCodeClient, OpenCodeHttpError, OpenCodeRequestOptions, is_open_code_not_found};
use orq_adapter_opencode_1::agent_host::adapters::opencode::normalize::{
    CloseChildAgentsScope, NormalizeContext, NormalizeResult, NormalizerEmitter, NormalizerSignal, OpenCodeHeldRequest, OpenCodeHeldRequestType,
    REWIND_LEFT_BEHIND_REASON, close_child_work_left_behind, close_live_child_agents, emit_terminal_permission, emit_terminal_question,
    end_interruption_if_new_run, has_live_child_agents, normalize_open_code_event, open_held_request, open_permission_card, settle_child_survival,
};
use orq_adapter_opencode_1::agent_host::adapters::opencode::routes::{
    CreateSessionBody, ForkBody, OpenCodeMessageWithParts, OpenCodePartInput, PromptAsyncBody, PromptAsyncModel, SessionCommandBody, SummarizeBody,
    UpdateSessionBody, open_code_routes,
};
use orq_adapter_opencode_1::agent_host::adapters::opencode::ruleset::{
    OpenCodePermissionRuleset, build_open_code_permission_rules, to_open_code_permission_reply,
};
use orq_adapter_opencode_1::agent_host::adapters::opencode::session_tools::{
    OpenCodeSessionToolsLaunch, SessionToolIsolation, disconnect_open_code_session_tools, register_open_code_session_tools, resolve_open_code_denials,
    with_session_tool_instructions, with_session_tool_rules,
};
use orq_adapter_opencode_3::agent_host::adapters::opencode::server::OpenCodeServerHandle;
use orq_adapters_1::agent_host::adapters::attachment_lines::{AttachmentPathLine, append_attachment_path_lines, plan_attachments};
use orq_agent_host_boxes_1::agent_host::adapter::{
    APPROVAL_REDIRECT_MESSAGE, AdapterContext, ApprovalResponseOptions, RollbackTarget, SendTurnInput, SendTurnResult, approval_feedback_text,
};
use orq_agent_host_support_2::agent_host::support::deadline::{AGENT_HOST_DEADLINES, DeadlineOptions, with_deadline};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    ApprovalDecision, AttachmentRef, InteractionMode, ModelSelection, ProviderRefs, ProviderSession, ProviderSessionStatus, ProviderThreadTurnSnapshot,
    RuntimeErrorClass, RuntimeErrorPayload, RuntimeEvent, RuntimeEventBase, RuntimeEventBody, RuntimeEventRaw, RuntimeEventRawSource, RuntimeMode,
    RuntimeSessionExitKind, RuntimeSessionState, RuntimeTurnState, RuntimeWarningPayload, SessionExitedPayload, SessionStartedPayload,
    SessionStateChangedPayload, ThreadSnapshot, ThreadStartedPayload, TurnAbortedPayload, TurnCompletedPayload, TurnStartedPayload,
};
use orq_github_links_1::agent_host::adapters::opencode::util::{Mutex, backoff_ms, delay, for_each_limited};
use rt::abort::AbortController;
use rt::json::{get_str, record};
use rt::{Deferred, Error, LocalBoxFuture, Promise, Result, re, str16};
use serde::Serialize;
use serde_json::{Map, Value, json};
use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::future::Future;
use std::pin::Pin;
use std::rc::Rc;
use std::task::Poll;

use super::sse::read_sse_frames;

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
    let raw = record(raw)?;
    if raw.get("schemaVersion").and_then(Value::as_f64) != Some(OPENCODE_RESUME_VERSION as f64) {
        return None;
    }
    let session_id = str16::trim(raw.get("sessionId")?.as_str()?);
    if session_id.is_empty() {
        return None;
    }
    let id = |value: &Value| value.as_str().filter(|id| !id.is_empty()).map(str::to_owned);
    let pair = |pair: &Value| match pair.as_array()?.as_slice() {
        [original, current] => Some((id(original)?, id(current)?)),
        _ => None,
    };
    let forked_message_ids = raw.get("forkedMessageIds").and_then(Value::as_array).map(|pairs| pairs.iter().filter_map(pair).collect());
    Some(OpenCodeResumeCursor { forked_message_ids, ..OpenCodeResumeCursor::new(session_id) })
}

const MESSAGE_ID_ALPHABET: &[u8] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";

/// `msg_` + 48-bit sortable time + 14 random alphanumerics: OpenCode's own shape.
fn mint_open_code_message_id(now_ms: i64) -> String {
    // The millisecond of the last id, and how many it has had.
    thread_local!(static LAST: Cell<(i64, i64)> = const { Cell::new((-1, 0)) });
    let (last_ms, minted) = LAST.get();
    let counter = if now_ms == last_ms { minted + 1 } else { 1 };
    LAST.set((now_ms, counter));
    let encoded_time = (now_ms * 0x1000 + counter) & 0xffff_ffff_ffff;
    let random: String = rt::crypto::random_bytes(14).iter().map(|byte| MESSAGE_ID_ALPHABET[*byte as usize % MESSAGE_ID_ALPHABET.len()] as char).collect();
    format!("msg_{encoded_time:012x}{random}")
}

/// `"<providerID>/<modelID>"`; the model id itself may contain slashes.
fn parse_open_code_model_slug(slug: &str) -> Option<PromptAsyncModel> {
    let (provider_id, model_id) = str16::trim(slug).split_once('/').filter(|(provider, model)| !provider.is_empty() && !model.is_empty())?;
    Some(PromptAsyncModel { provider_id: provider_id.to_owned(), model_id: model_id.to_owned() })
}

fn selected_option(selection: &ModelSelection, id: &str) -> Option<String> {
    let option = selection.options.as_ref()?.iter().find(|option| option.id == id)?;
    option.value.as_str().map(str16::trim).filter(|value| !value.is_empty()).map(str::to_owned)
}

/// The per-turn `system` addendum. `session.command` accepts none, so a native slash command runs without it (§4.6.5): a documented gap, not a
/// bug.
fn build_runtime_instructions(model: &str) -> String {
    let single = re!(r"\s+", "g").replace(model, " ");
    let single = str16::trim(&single);
    let model_info = if !single.is_empty() && single != "auto" { format!(", as {single}") } else { String::new() };
    format!(
        "<runtime_info>In case you're asked: you are running inside Orquester's agent chat through the OpenCode harness{model_info}. No need to mention this otherwise. You can embed images in your response using Markdown with absolute file paths.</runtime_info>"
    )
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

/// What `GET /session/status` says of the session ([`OpenCodeThreadSession::poll_session_status`]).
enum PolledStatus {
    Idle,
    Busy,
    /// Undecidable, and why.
    Unknown(String),
}

/// Whose a session is, by its `parentID` chain ([`OpenCodeThreadSession::resolve_session_root`]).
enum SessionRoot {
    /// This thread's.
    Descendant,
    /// The walk completed and the root is somebody else's, or the session is gone. Definitive: retrying cannot change it.
    Foreign,
    /// The walk could not complete (a transient read error, a cycle, the 32-step cap). Only this one is worth a retry.
    Unknown,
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
        rt::spawn(Self::open(deps, input))
    }

    async fn open(deps: OpenCodeThreadSessionDeps, input: StartOpenCodeSessionInput) -> Result<Rc<Self>> {
        let StartOpenCodeSessionInput {
            thread_id,
            cwd,
            title,
            model_selection: ModelSelection { model, .. },
            runtime_mode,
            resume_cursor,
            require_resume,
            context_limits,
            server,
            session_tools,
            isolate_session_tools,
            denied_mcp_servers,
        } = input;
        let client = server.client(&cwd, None);
        // The session-tool isolation rules ride every ruleset this session sends (`session_tools.rs`); none without session tools.
        let isolate_session_tools = isolate_session_tools || session_tools.is_some();
        // §12.1: the thread's denied MCP servers, disconnected on this instance and ruled out.
        let denied_servers = denied_mcp_servers.or_else(|| session_tools.as_ref()?.deny.clone()).unwrap_or_default();
        let denied_rules = resolve_denials(&client, &denied_servers, &deps.ctx).await;
        let ruleset = permission_ruleset(runtime_mode, isolate_session_tools, session_tools.as_ref(), &denied_rules);
        let resume = parse_open_code_resume(resume_cursor.as_ref());
        if let Some(session_tools) = &session_tools {
            // Before the session exists, so its first prompt is offered the tools. A failed registration costs the tools, never the thread.
            if let Err(error) = register_open_code_session_tools(&client, session_tools).await {
                deps.ctx.logger.warn(
                    "opencode: could not register the session-tool server",
                    Some(json!({ "threadId": thread_id, "error": error.message() }).into()),
                );
            }
        }

        let bounded = || OpenCodeRequestOptions::new(AGENT_HOST_DEADLINES.session_open_ms);
        let mut adopted: Option<OpenCodeSessionInfo> = None;
        if let Some(resume) = &resume {
            match client.get(&open_code_routes::session(&resume.session_id), bounded()).await {
                Ok(info) => adopted = info,
                Err(error) => {
                    if require_resume || !is_open_code_not_found(&error) {
                        return Err(error);
                    }
                    deps.ctx.logger.warn(
                        "opencode resume session is gone; starting fresh",
                        Some(json!({ "threadId": thread_id, "sessionId": resume.session_id }).into()),
                    );
                }
            }
        }

        let in_place = adopted.as_ref().is_some_and(|adopted| same_directory(adopted.directory.as_deref(), &cwd));
        if require_resume && !in_place {
            // The usual directory-move fork would replace every id the cut names.
            return Err(Error::new("Cannot rewind without the saved OpenCode conversation in this directory."));
        }
        let permission = UpdateSessionBody { permission: ruleset };
        let session_id = match adopted {
            Some(adopted) if in_place => {
                client.patch::<Value>(&open_code_routes::session(&adopted.id), bounded().body(&permission)).await?;
                adopted.id
            }
            Some(adopted) => {
                // The thread moved (a worktree, a renamed project). Fork into the requested directory rather than minting an empty session: the
                // fork carries the full history. NOTE (fixtures README observation 17): a fork RE-MINTS every message id, so nothing the host
                // persisted that points at an upstream message id survives this.
                deps.ctx.logger.info(
                    "opencode session was created under another directory; forking",
                    Some(json!({ "threadId": thread_id, "from": adopted.directory, "to": cwd }).into()),
                );
                let body = ForkBody { message_id: None, directory: Some(cwd.clone()) };
                let forked = client.post::<Value>(&open_code_routes::fork(&adopted.id), bounded().body(&body)).await?;
                let forked = get_str(&forked, &["id"]).ok_or_else(|| Error::new("OpenCode session fork returned no session payload."))?;
                client.patch::<Value>(&open_code_routes::session(forked), bounded().body(&permission)).await?;
                forked.to_owned()
            }
            None => {
                let body = CreateSessionBody { title, permission: permission.permission };
                let created = client.post::<Value>(open_code_routes::SESSIONS, bounded().body(&body)).await?;
                get_str(&created, &["id"]).ok_or_else(|| Error::new("OpenCode session create returned no session payload."))?.to_owned()
            }
        };

        let now = deps.ctx.clock.now_iso();
        let context_limits = context_limits.unwrap_or_default();
        let state = create_session_state(CreateSessionStateInput {
            thread_id: thread_id.clone(),
            open_code_session_id: session_id.clone(),
            directory: cwd.clone(),
            runtime_mode,
            context_max_tokens: context_limits.get(&model).copied(),
        });
        let restored_cursor = resume.filter(|resume| in_place && resume.session_id == session_id);
        let cursor = restored_cursor.clone().unwrap_or_else(|| OpenCodeResumeCursor::new(session_id.clone())).to_value();
        let record = ProviderSession {
            thread_id,
            status: ProviderSessionStatus::Starting,
            runtime_mode,
            cwd: Some(cwd),
            model: Some(model.clone()),
            resume_cursor: Some(cursor.clone()),
            active_turn_id: None,
            created_at: now.clone(),
            updated_at: now,
            last_error: None,
        };

        let session = Rc::new(Self {
            state: RefCell::new(state),
            deps,
            server: server.clone(),
            client,
            record: RefCell::new(record),
            prompt_lock: Mutex::new(),
            pump_abort: AbortController::new(),
            first_connection: Deferred::new(),
            closed_deferred: Deferred::new(),
            ancestry_attempts: RefCell::default(),
            interrupt_flights: RefCell::default(),
            descendant_aborts: RefCell::default(),
            interrupts_begun: Cell::new(0),
            pump_connections: Cell::new(0),
            closed: Cell::new(false),
            closing: RefCell::default(),
            last_model_slug: RefCell::new(model),
            context_limits,
            forked_message_ids: RefCell::new(restored_cursor.and_then(|cursor| cursor.forked_message_ids).into_iter().flatten().collect()),
            session_tools,
            isolate_session_tools,
            denied_rules: RefCell::new(denied_rules),
            denied_servers,
        });

        session.emit(
            None,
            None,
            RuntimeEventBody::SessionStarted(SessionStartedPayload {
                message: Some(format!("OpenCode {} on {}", server.version, server.url)),
                resume: in_place.then_some(cursor),
            }),
        );
        session.emit(None, None, RuntimeEventBody::ThreadStarted(ThreadStartedPayload { provider_thread_id: session_id }));

        rt::spawn(session.clone().pump()).detach();
        let first_connection = session.first_connection.promise();
        let connected = with_deadline(
            async move {
                first_connection.await;
                Ok(())
            },
            DeadlineOptions::new("opencode event stream", FIRST_CONNECTION_TIMEOUT_MS).signal(session.deps.ctx.signal.clone()),
        );
        if let Err(error) = connected.await {
            session.stop(OpenCodeStopInput::new("event stream did not connect", true)).await;
            return Err(error);
        }

        // The server dying is what settles every thread it carried: a running state never outlives its process (§3.1/§4.1).
        //
        // `server.exited` is the SAME promise for every handle of a project's server: racing it against the session's own closed signal lets
        // this session be collected as soon as it stops, rather than for as long as the project keeps any thread open.
        let (watched, mut exited, mut closed) = (session.clone(), server.exited.clone(), session.closed_signal());
        rt::spawn(async move {
            // A server that is gone already ends the session only once `ready` is said and the caller has it, as a promise's callbacks would: it
            // keeps the session it is given, and `on_closed` is what drops it.
            rt::promise::after_microtasks(3).await;
            let outcome = std::future::poll_fn(|cx| match Pin::new(&mut exited).poll(cx) {
                Poll::Ready(reason) => Poll::Ready(Some(reason)),
                Poll::Pending => Pin::new(&mut closed).poll(cx).map(|()| None),
            });
            if let Some(reason) = outcome.await {
                watched.stop(OpenCodeStopInput::new(format!("OpenCode server {}", describe_reason(reason.kind())), false)).detach();
            }
        })
        .detach();

        session.update_record(|record| record.status = ProviderSessionStatus::Ready);
        session.emit(None, None, RuntimeEventBody::SessionStateChanged(SessionStateChangedPayload::new(RuntimeSessionState::Ready)));
        Ok(session)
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

    // --- event plumbing ---

    /// An event's envelope. `raw`: the frame that triggered it, kept for §4.2 correlation.
    fn base(&self, turn_id: Option<&str>, raw: Option<&Value>) -> RuntimeEventBase {
        let (event_id, created_at) = (self.deps.ctx.ids.event_id(), self.deps.ctx.clock.now_iso());
        let state = self.state.borrow();
        RuntimeEventBase {
            event_id,
            thread_id: state.thread_id.clone(),
            created_at,
            turn_id: turn_id.map(str::to_owned),
            provider_refs: Some(ProviderRefs { provider_turn_id: Some(state.open_code_session_id.clone()), ..ProviderRefs::default() }),
            raw: raw.map(|raw| RuntimeEventRaw {
                source: RuntimeEventRawSource::OpencodeSdkEvent,
                method: None,
                message_type: get_str(raw, &["type"]).map(str::to_owned),
                payload: raw.clone(),
            }),
            ..RuntimeEventBase::default()
        }
    }

    fn emit(&self, turn_id: Option<&str>, raw: Option<&Value>, body: RuntimeEventBody) {
        let event = RuntimeEvent::new(self.base(turn_id, raw), body);
        (self.deps.emit)(event);
    }

    fn emit_all(&self, events: Vec<RuntimeEvent>) {
        for event in events {
            (self.deps.emit)(event);
        }
    }

    /// The normaliser's answer: its rows, then what to act on.
    fn apply(self: &Rc<Self>, result: NormalizeResult) {
        self.emit_all(result.events);
        for signal in result.signals {
            self.handle_signal(signal);
        }
    }

    /// Wait `ms` before the next attempt; the stop ends it early.
    async fn backoff(&self, ms: i64) {
        delay(ms, Some(&self.pump_abort.signal())).await;
    }

    /// Run `work` as an interrupt (`OpenCodeSessionState::interrupting`): from its first step to its last, a request is held (`holds_requests` in
    /// `normalize.rs`), and judged only once every abort is over (`aborts_settled`): the abort is what ends an asker, and a Stop's first step,
    /// withdrawing the parked cards, comes before it.
    async fn as_interrupt<T>(&self, work: impl Future<Output = T>) -> T {
        let flight = Deferred::new();
        self.interrupt_flights.borrow_mut().push(flight.promise());
        self.interrupts_begun.set(self.interrupts_begun.get() + 1);
        {
            let mut state = self.state.borrow_mut();
            state.interrupting = true;
            // Only an idle from here on says the run this interrupts is over.
            state.idle_after_interrupt = false;
        }
        let result = work.await;
        self.interrupt_flights.borrow_mut().retain(|other| !other.ptr_eq(&flight.promise()));
        {
            let mut state = self.state.borrow_mut();
            state.interrupting = !self.interrupt_flights.borrow().is_empty();
            if !state.interrupting {
                // A new run said `busy` while this was under way, after the stopped run's idle: its leftovers are over now.
                end_interruption_if_new_run(&mut state);
            }
        }
        flight.resolve(());
        result
    }

    /// Settles once no interrupt is in flight, one that begins meanwhile included.
    async fn interrupts_settled(&self) {
        loop {
            let flights = self.interrupt_flights.borrow().clone();
            if flights.is_empty() {
                return;
            }
            for flight in flights {
                flight.await;
            }
        }
    }

    /// Settles once no interrupt is in flight and no descendant abort a failed Stop's end sent is (`descendant_aborts`), one that begins meanwhile
    /// included. The abort is what ends a child or an asker, so a judge asks the server about one only once every abort that may end it is over.
    async fn aborts_settled(&self) {
        loop {
            let mut flights = self.interrupt_flights.borrow().clone();
            flights.extend(self.descendant_aborts.borrow().iter().cloned());
            if flights.is_empty() {
                return;
            }
            for flight in flights {
                flight.await;
            }
        }
    }

    /// §3.1: every live task is closed with `task.completed {status:"stopped"}`, which the roster folds to `interrupted` (§7.6), before the turn or
    /// the session settles. A subagent row must never outlive the process that ran it.
    fn close_child_agents(&self, reason: &str, scope: CloseChildAgentsScope) {
        let events = close_live_child_agents(&mut self.state.borrow_mut(), &self.normalize_context(), Some(reason), scope);
        self.emit_all(events);
    }

    /// Whether any subagent is still live: §6.4's `background_liveness` input.
    pub fn has_live_subagents(&self) -> bool {
        has_live_child_agents(&self.state.borrow())
    }

    /// Agent profile §4.8: nothing runs on this thread: no turn, no prompt or compaction or rollback in progress, no run the server says is busy, no
    /// interrupt ending, no request waiting on the user, no live subagent (a background `task` can wake the parent later, which needs the
    /// stream). Only such a session may be let go of by a server recycle.
    pub fn is_idle_for_recycle(&self) -> bool {
        let state = self.state.borrow();
        !self.closed.get()
            && !self.prompt_lock.busy()
            && state.active_turn_id.is_none()
            && !state.parent_busy
            && !state.host_compacting
            && !state.interrupting
            && state.failed_stop_turn_id.is_none()
            && state.prompt_admission.is_none()
            && state.pending_idle_reconciliation.is_none()
            && state.cancellation.is_none()
            && state.pending_permissions.is_empty()
            && state.pending_questions.is_empty()
            && state.held_request_ids.is_empty()
            && state.request_relation_retries.is_empty()
            && self.interrupt_flights.borrow().is_empty()
            && self.descendant_aborts.borrow().is_empty()
            && !has_live_child_agents(&state)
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
        if !self.is_idle_for_recycle() {
            return false;
        }
        self.closed.set(true);
        self.state.borrow_mut().stopped = true;
        self.closing.replace(Some(Promise::resolved(())));
        self.closed_deferred.resolve(());
        self.cancel_idle_reconciliation();
        self.pump_abort.abort();
        // The server is about to be recycled with its registrations; the next start registers afresh under a new credential.
        if let Some(session_tools) = &self.session_tools {
            session_tools.revoke();
        }
        self.server.release();
        let thread_id = self.state.borrow().thread_id.clone();
        (self.deps.on_closed)(&thread_id);
        true
    }

    fn normalize_context(&self) -> NormalizeContext {
        let (ids, clock) = (self.deps.ctx.ids.clone(), self.deps.ctx.clock.clone());
        NormalizeContext { event_id: Rc::new(move || ids.event_id()), now_iso: Rc::new(move || clock.now_iso()) }
    }

    /// The record with `patch` over it, stamped, and carrying the cursor of now.
    fn update_record(&self, patch: impl FnOnce(&mut ProviderSession)) {
        let (updated_at, cursor) = (self.deps.ctx.clock.now_iso(), self.resume_cursor().to_value());
        let mut record = self.record.borrow_mut();
        patch(&mut record);
        record.updated_at = updated_at;
        record.resume_cursor = Some(cursor);
    }

    fn stopping(&self) -> bool {
        self.closed.get() || self.pump_abort.signal().aborted()
    }

    /// The SSE pump. It reconnects on its own: a dropped stream is a warning, not a dead session, but a **reconnect** marks usage incomplete and
    /// re-arms both completion machines, because frames were missed (§4.5).
    async fn pump(self: Rc<Self>) {
        let mut attempt = 0;
        let mut warned = false;
        while !self.stopping() {
            if let Err(error) = self.read_stream(&mut attempt, &mut warned).await {
                if self.stopping() {
                    break;
                }
                if !warned {
                    warned = true;
                    self.warn_of_stream("OpenCode connection lost. Reconnecting.", error.message().into());
                }
            }
            if self.stopping() {
                break;
            }
            self.backoff(backoff_ms(attempt, 250, 5_000)).await;
            attempt += 1;
        }
    }

    /// One connection of [`Self::pump`], to its end.
    async fn read_stream(self: &Rc<Self>, attempt: &mut i64, warned: &mut bool) -> Result<()> {
        let response = self.client.open_event_stream(&self.pump_abort.signal()).await?;
        self.pump_connections.set(self.pump_connections.get() + 1);
        if self.pump_connections.get() == 1 {
            self.first_connection.resolve(());
        } else {
            self.on_reconnect();
        }
        let mut saw_frame = false;
        let mut frames = read_sse_frames(response.body());
        while let Some(frame) = frames.next().await? {
            if !saw_frame {
                // The backoff resets on PROGRESS, not on a successful connect. A server that answers `200 text/event-stream` and immediately closes
                // the body would otherwise drive a flat 250 ms loop that re-arms both completion machines four times a second.
                saw_frame = true;
                *attempt = 0;
                *warned = false;
            }
            if self.closed.get() {
                frames.return_().await;
                break;
            }
            self.handle_frame(&frame.data);
        }
        if !saw_frame && !self.closed.get() && !*warned {
            *warned = true;
            self.warn_of_stream("OpenCode accepted the event stream but sent nothing. Reconnecting.", json!({ "attempt": *attempt }));
        }
        Ok(())
    }

    fn warn_of_stream(&self, message: &str, detail: Value) {
        let turn_id = self.state.borrow().active_turn_id.clone();
        self.emit(turn_id.as_deref(), None, warning(message, detail));
    }

    fn on_reconnect(self: &Rc<Self>) {
        let (turn_id, admission) = {
            let mut state = self.state.borrow_mut();
            if let Some(usage) = &mut state.turn_token_usage {
                usage.complete = false;
            }
            // Frames were missed: a run's `busy` seen before the gap may have ended in it, so it is no evidence for a reply after it
            // (`claim_reply`). A live run says `busy` again at its next loop iteration.
            state.parent_busy = false;
            (state.active_turn_id.clone(), state.prompt_admission.clone())
        };
        let Some(turn_id) = turn_id else { return };
        match admission {
            Some(admission) => self.recover_admission(admission),
            None => self.schedule_idle_reconciliation(&turn_id, json!({ "type": "server.reconnected" })),
        }
        rt::spawn(self.clone().recover_pending_requests()).detach();
    }

    fn handle_frame(self: &Rc<Self>, data: &str) {
        let Ok(parsed) = rt::json::parse(data) else { return };
        let Some(raw) = as_raw_event(&parsed) else { return };
        let thread_id = self.state.borrow().thread_id.clone();
        self.deps.ctx.log_raw_frame(&thread_id, &json!({ "source": "opencode.sdk.event", "messageType": raw.r#type, "payload": raw }));
        let result = normalize_open_code_event(&mut self.state.borrow_mut(), &raw, &self.normalize_context());
        self.apply(result);
    }

    fn handle_signal(self: &Rc<Self>, signal: NormalizerSignal) {
        match signal {
            NormalizerSignal::StatusBusy => {
                self.cancel_idle_reconciliation();
                let (admission, active) = {
                    let mut state = self.state.borrow_mut();
                    state.awaiting_busy_after_interruption = false;
                    (state.prompt_admission.clone(), state.active_turn_id.clone())
                };
                if let Some(admission) = admission.filter(|admission| active.as_ref() == Some(&admission.borrow().turn_id)) {
                    admission.borrow_mut().busy_observed = true;
                    self.recover_admission(admission);
                }
                let active = self.state.borrow().active_turn_id.clone();
                self.update_record(|record| {
                    record.status = ProviderSessionStatus::Running;
                    if active.is_some() {
                        record.active_turn_id = active;
                    }
                });
            }
            NormalizerSignal::StatusIdle { raw } | NormalizerSignal::SessionIdle { raw } => self.on_idle(raw),
            NormalizerSignal::UserMessageObserved { message_id } => {
                let admission = self.state.borrow().prompt_admission.clone();
                let Some(admission) = admission.filter(|admission| admission.borrow().message_id == message_id) else { return };
                admission.borrow_mut().message_observed = true;
                if !admission.borrow().accepted {
                    return;
                }
                self.settle_admission(&admission);
            }
            NormalizerSignal::AutoReplyPermission { request, raw } => rt::spawn(self.clone().auto_reply_once(request, raw)).detach(),
            NormalizerSignal::TurnFailed { message } => self.fail_active_turn(&message),
            NormalizerSignal::AncestryProbe { session_id, raw } => rt::spawn(self.clone().resolve_ancestry(session_id, raw)).detach(),
            NormalizerSignal::Compacted => {}
            NormalizerSignal::TurnWoken { turn_id } => {
                // The parent's reply to a prompt the server wrote itself (a background `task` call's answer) opened this turn (`claim_reply`). From
                // here it is any turn: the machines above settle it.
                self.cancel_idle_reconciliation();
                self.update_record(|record| {
                    record.status = ProviderSessionStatus::Running;
                    record.active_turn_id = Some(turn_id);
                    record.last_error = None;
                });
            }
            NormalizerSignal::RequestAfterInterrupt { held, raw } => rt::spawn(self.clone().judge_held_request(held, raw)).detach(),
            NormalizerSignal::ChildReportsRun { child_id, check_id } => rt::spawn(self.clone().judge_child_survival(child_id, check_id)).detach(),
        }
    }

    // --- completion machines (§4.5) ---

    /// An accepted prompt whose user message was seen: machine (3) is over, and an idle it held back goes to machine (2).
    fn settle_admission(self: &Rc<Self>, admission: &Rc<RefCell<OpenCodePromptAdmission>>) {
        let idle = admission.borrow().idle_during_admission.clone();
        self.drop_admission();
        if let Some(idle) = idle {
            self.schedule_idle_reconciliation(&idle.turn_id, idle.raw);
        }
    }

    fn drop_admission(&self) {
        let mut state = self.state.borrow_mut();
        state.prompt_admission = None;
        state.awaiting_busy_after_interruption = false;
    }

    /// Every deferral condition, in T3's order.
    fn on_idle(self: &Rc<Self>, raw: Value) {
        let (turn_id, cancellation, failed_stop, admission) = {
            let state = self.state.borrow();
            let Some(turn_id) = state.active_turn_id.clone() else { return };
            let failed_stop = state.failed_stop_turn_id.as_ref() == Some(&turn_id);
            (turn_id, state.cancellation.clone(), failed_stop, state.prompt_admission.clone())
        };
        if let Some(cancellation) = cancellation.filter(|cancellation| cancellation.borrow().turn_id.as_ref() == Some(&turn_id)) {
            cancellation.borrow_mut().deferred_idle = true;
            return;
        }
        // A Stop of this turn failed before the stream said the run was over, and now it has: the turn ends as that Stop would have ended it.
        if failed_stop {
            self.end_failed_stop_turn(&turn_id);
            return;
        }
        if let Some(admission) = admission.filter(|admission| admission.borrow().turn_id == turn_id) {
            admission.borrow_mut().idle_during_admission = Some(OpenCodeAdmissionIdle { turn_id, raw });
            self.recover_admission(admission);
            return;
        }
        let (awaiting_busy, reconcile, generation) = {
            let state = self.state.borrow();
            (state.awaiting_busy_after_interruption, state.reconcile_idle_status, state.prompt_generation)
        };
        if awaiting_busy {
            return;
        }
        if reconcile {
            self.schedule_idle_reconciliation(&turn_id, raw);
            return;
        }
        self.complete_turn(&turn_id, generation, &raw);
    }

    fn cancel_idle_reconciliation(&self) {
        let pending = self.state.borrow_mut().pending_idle_reconciliation.take();
        if let Some(pending) = pending {
            pending.borrow_mut().cancelled = true;
        }
    }

    /// Machine (2). On an idle for the active turn, poll `GET /session/status` with a 1 s timeout and one retry: a **missing entry counts as idle**
    /// (fixtures README observation 7), `busy`/`retry` abandons unless a newer idle marked it dirty, and undecidable emits one `runtime.warning` and
    /// backs off `min(250·2^n, 5000)`.
    fn schedule_idle_reconciliation(self: &Rc<Self>, turn_id: &str, raw: Value) {
        let (existing, prompt_generation) = {
            let state = self.state.borrow();
            (state.pending_idle_reconciliation.clone(), state.prompt_generation)
        };
        if let Some(existing) = existing {
            let mut existing = existing.borrow_mut();
            if existing.turn_id == turn_id && existing.prompt_generation == prompt_generation {
                existing.raw = raw;
                existing.dirty = true;
                return;
            }
        }
        self.cancel_idle_reconciliation();
        let pending = Rc::new(RefCell::new(OpenCodeIdleReconciliation {
            turn_id: turn_id.to_owned(),
            prompt_generation,
            raw,
            warned: false,
            dirty: false,
            running: true,
            cancelled: false,
        }));
        self.state.borrow_mut().pending_idle_reconciliation = Some(pending.clone());
        rt::spawn(self.clone().run_idle_reconciliation(pending)).detach();
    }

    async fn run_idle_reconciliation(self: Rc<Self>, pending: Rc<RefCell<OpenCodeIdleReconciliation>>) {
        self.reconcile_idle(&pending).await;
        self.drop_reconciliation(&pending);
    }

    /// `pending` is over, if it is still the one under way.
    fn drop_reconciliation(&self, pending: &Rc<RefCell<OpenCodeIdleReconciliation>>) {
        self.state.borrow_mut().pending_idle_reconciliation.take_if(|current| Rc::ptr_eq(current, pending));
    }

    async fn reconcile_idle(self: &Rc<Self>, pending: &Rc<RefCell<OpenCodeIdleReconciliation>>) {
        let (turn_id, generation) = {
            let pending = pending.borrow();
            (pending.turn_id.clone(), pending.prompt_generation)
        };
        let current = || {
            let state = self.state.borrow();
            state.pending_idle_reconciliation.as_ref().is_some_and(|current| Rc::ptr_eq(current, pending)) && !pending.borrow().cancelled
        };
        let same_turn = || {
            let state = self.state.borrow();
            state.active_turn_id.as_ref() == Some(&turn_id) && state.prompt_generation == generation
        };
        let mut attempt = 0;
        while current() {
            if self.closed.get() || !same_turn() || self.state.borrow().awaiting_busy_after_interruption {
                self.drop_reconciliation(pending);
                return;
            }
            let status = self.poll_session_status().await;
            if !current() || !same_turn() {
                return;
            }
            let detail = match status {
                PolledStatus::Idle => {
                    self.drop_reconciliation(pending);
                    let raw = pending.borrow().raw.clone();
                    self.complete_turn(&turn_id, generation, &raw);
                    return;
                }
                PolledStatus::Busy => {
                    if std::mem::take(&mut pending.borrow_mut().dirty) {
                        continue;
                    }
                    self.drop_reconciliation(pending);
                    return;
                }
                PolledStatus::Unknown(detail) => detail,
            };
            if !std::mem::replace(&mut pending.borrow_mut().warned, true) {
                self.emit(Some(&turn_id), None, warning("OpenCode turn completion is waiting for session status.", detail.into()));
            }
            self.backoff(backoff_ms(attempt, 250, 5_000)).await;
            attempt += 1;
        }
    }

    async fn poll_session_status(&self) -> PolledStatus {
        // One retry, on a read that failed.
        if let Ok(status) = self.read_own_status().await {
            return status;
        }
        self.read_own_status().await.unwrap_or_else(|error| PolledStatus::Unknown(error.message().to_owned()))
    }

    async fn read_own_status(&self) -> Result<PolledStatus> {
        let map = self.client.get::<Value>(open_code_routes::SESSION_STATUS, OpenCodeRequestOptions::new(1_000)).await?;
        let Value::Object(map) = map else {
            return Ok(PolledStatus::Unknown("session.status returned a non-object body.".to_owned()));
        };
        let entry = match map.get(&self.state.borrow().open_code_session_id) {
            // A missing entry IS idle: an idle session is simply absent from the map (fixtures README observation 7).
            None => return Ok(PolledStatus::Idle),
            Some(Value::Null) => return Err(Error::type_error("Cannot read properties of null (reading 'type')")),
            Some(entry) => entry,
        };
        let kind = entry.get("type");
        Ok(match kind.and_then(Value::as_str) {
            Some("idle") => PolledStatus::Idle,
            Some("busy" | "retry") => PolledStatus::Busy,
            _ => PolledStatus::Unknown(format!("unrecognised status '{}'", kind.map_or_else(|| "undefined".to_owned(), rt::json::string))),
        })
    }

    fn recover_admission(self: &Rc<Self>, admission: Rc<RefCell<OpenCodePromptAdmission>>) {
        rt::spawn(self.clone().run_prompt_admission_recovery(admission)).detach();
    }

    /// Machine (3). For **idle arriving before `promptAsync` returns**: confirm the user message exists via `GET /session/{id}/message/{msgId}`, poll
    /// status, and require **two consecutive idle confirmations** before completing. After five attempts it hard-fails with
    /// `turn.completed {state:"failed"}` plus `runtime.error {transport_error}`, which is also the terminal path for fixtures README observation 14:
    /// a prompt admitted, gone busy, gone idle and produced nothing at all.
    async fn run_prompt_admission_recovery(self: Rc<Self>, admission: Rc<RefCell<OpenCodePromptAdmission>>) {
        {
            let mut admission = admission.borrow_mut();
            if admission.recovering || admission.cancelled {
                return;
            }
            admission.recovering = true;
        }
        self.confirm_admission(&admission).await;
        admission.borrow_mut().recovering = false;
    }

    async fn confirm_admission(self: &Rc<Self>, admission: &Rc<RefCell<OpenCodePromptAdmission>>) {
        let (turn_id, message_id, generation) = {
            let admission = admission.borrow();
            (admission.turn_id.clone(), admission.message_id.clone(), admission.generation)
        };
        for attempt in 0..ADMISSION_MAX_ATTEMPTS {
            if !self.admission_still_current(admission) {
                return;
            }
            if !admission.borrow().message_observed {
                let seen = self.confirm_user_message(&message_id).await;
                if !self.admission_still_current(admission) {
                    return;
                }
                if seen {
                    admission.borrow_mut().message_observed = true;
                    let mut state = self.state.borrow_mut();
                    state.message_role_by_id.insert(message_id.clone(), OpenCodeMessageRole::User);
                    state.text_parts_by_message_id.shift_remove(&message_id);
                }
            }

            // A native command's response only arrives once generation finished, so its receipt, not a submit cap, is what proves admission.
            if !admission.borrow().accepted {
                self.backoff(backoff_ms(attempt, 250, 2_000)).await;
                continue;
            }

            let status = self.poll_session_status().await;
            if !self.admission_still_current(admission) {
                return;
            }
            match status {
                PolledStatus::Busy => {
                    {
                        let mut admission = admission.borrow_mut();
                        admission.busy_observed = true;
                        admission.idle_status_confirmations = 0;
                    }
                    self.drop_admission();
                    return;
                }
                PolledStatus::Idle => {
                    let (idle, message_observed, busy_observed) = {
                        let admission = admission.borrow();
                        let idle = admission.idle_during_admission.clone().or_else(|| admission.prior_idle.clone());
                        (idle, admission.message_observed, admission.busy_observed)
                    };
                    if let Some(idle) = idle.filter(|_| message_observed || busy_observed) {
                        self.drop_admission();
                        self.schedule_idle_reconciliation(&turn_id, idle.raw);
                        return;
                    }
                    if message_observed {
                        admission.borrow_mut().idle_status_confirmations += 1;
                        if admission.borrow().idle_status_confirmations >= 2 {
                            self.drop_admission();
                            self.complete_turn(&turn_id, generation, &json!({ "type": "session.status.recovered" }));
                            return;
                        }
                    }
                }
                PolledStatus::Unknown(_) => admission.borrow_mut().idle_status_confirmations = 0,
            }
            self.backoff(backoff_ms(attempt, 250, 2_000)).await;
        }
        self.fail_prompt_admission(admission).await;
    }

    fn admission_still_current(&self, admission: &Rc<RefCell<OpenCodePromptAdmission>>) -> bool {
        let (state, current) = (self.state.borrow(), admission.borrow());
        !self.closed.get()
            && state.prompt_admission.as_ref().is_some_and(|pending| Rc::ptr_eq(pending, admission))
            && state.active_turn_id.as_ref() == Some(&current.turn_id)
            && state.prompt_generation == current.generation
            && !current.cancelled
    }

    async fn confirm_user_message(&self, message_id: &str) -> bool {
        let path = open_code_routes::message(&self.session_id(), message_id);
        let message = self.client.get::<OpenCodeMessageWithParts>(&path, OpenCodeRequestOptions::new(1_000)).await;
        message.is_ok_and(|message| message.id() == Some(message_id) && message.role() == Some(OpenCodeMessageRole::User))
    }

    async fn fail_prompt_admission(&self, admission: &Rc<RefCell<OpenCodePromptAdmission>>) {
        if !self.admission_still_current(admission) {
            return;
        }
        let detail = "OpenCode accepted the prompt, but Orquester could not confirm its message or session status.";
        let turn_id = admission.borrow().turn_id.clone();
        // The abort is an interrupt like a Stop's: a request that reaches the thread while it runs, or after it before a new run says `busy`, is
        // judged on the server's word rather than shown to a run it may have ended.
        self.as_interrupt(async {
            let _ = self.abort_session(1_000, None).await;
            let token_usage = {
                let mut state = self.state.borrow_mut();
                let token_usage = take_turn_token_usage(&mut state, false);
                state.prompt_admission = None;
                close_turn(&mut state);
                // What the aborted run still sends is its leftovers, as after a Stop, which this replaces, if one was still lingering.
                state.interrupted_turn_id = Some(turn_id.clone());
                state.reconcile_idle_status = true;
                state.awaiting_busy_after_interruption = false;
                token_usage
            };
            self.update_record(|record| {
                record.status = ProviderSessionStatus::Error;
                record.last_error = Some(detail.to_owned());
                record.active_turn_id = None;
            });
            // Every child, a background one too: the abort above is 1.18.32's `SessionRunState.cancel`, which cancels the session's background jobs
            // (read from the source), unlike a turn that fails on its own.
            self.close_child_agents(detail, CloseChildAgentsScope::All);
            self.emit(
                Some(&turn_id),
                None,
                RuntimeEventBody::TurnCompleted(TurnCompletedPayload {
                    error_message: Some(detail.to_owned()),
                    token_usage: Some(token_usage),
                    ..TurnCompletedPayload::new(RuntimeTurnState::Failed)
                }),
            );
            self.emit(Some(&turn_id), None, RuntimeEventBody::RuntimeError(RuntimeErrorPayload::new(detail, RuntimeErrorClass::TransportError)));
        })
        .await;
    }

    fn complete_turn(self: &Rc<Self>, turn_id: &str, generation: i64, raw: &Value) {
        let failed_stop = {
            let state = self.state.borrow();
            if state.active_turn_id.as_deref() != Some(turn_id) || state.prompt_generation != generation {
                return;
            }
            state.failed_stop_turn_id.as_deref() == Some(turn_id)
        };
        // The run of a turn whose Stop failed is over, the server's status said so (Machine 2 after a reconnect, the admission's recovery): the turn
        // ends as that Stop would have ended it, as when its idle says so (`on_idle`).
        if failed_stop {
            self.end_failed_stop_turn(turn_id);
            return;
        }
        let (cost_usd, token_usage) = {
            let state = &mut *self.state.borrow_mut();
            let cost_usd = state.turn_token_usage.as_ref().map_or(0.0, |usage| usage.cost_usd);
            let token_usage = take_turn_token_usage(state, true);
            close_turn(state);
            end_interruption_before(state, turn_id);
            state.last_session_error_message = None;
            state.emitted_terminal_request_ids.extend(state.auto_replied_request_ids.drain(..));
            (cost_usd, token_usage)
        };
        self.cancel_idle_reconciliation();
        self.update_record(|record| {
            record.status = ProviderSessionStatus::Ready;
            record.active_turn_id = None;
        });
        rt::spawn(self.clone().recover_pending_requests()).detach();
        self.emit(
            Some(turn_id),
            Some(raw),
            RuntimeEventBody::TurnCompleted(TurnCompletedPayload {
                token_usage: Some(token_usage),
                total_cost_usd: (cost_usd > 0.0).then_some(cost_usd),
                ..TurnCompletedPayload::new(RuntimeTurnState::Completed)
            }),
        );
    }

    fn fail_active_turn(self: &Rc<Self>, message: &str) {
        let turn_id = self.state.borrow().active_turn_id.clone();
        self.cancel_idle_reconciliation();
        let token_usage = {
            let mut state = self.state.borrow_mut();
            let token_usage = turn_id.is_some().then(|| take_turn_token_usage(&mut state, false));
            close_turn(&mut state);
            state.reconcile_idle_status = false;
            if let Some(turn_id) = &turn_id {
                end_interruption_before(&mut state, turn_id);
            }
            token_usage
        };
        self.update_record(|record| {
            record.status = if turn_id.is_some() { ProviderSessionStatus::Ready } else { ProviderSessionStatus::Error };
            record.last_error = Some(message.to_owned());
            record.active_turn_id = None;
        });
        // A run in the background outlives the failure: 1.18.32 cancels its job only through `SessionRunState.cancel` (a Stop, a session stop, a
        // failed admission's abort), and this sends none (`close_live_child_agents`).
        self.close_child_agents(message, CloseChildAgentsScope::Foreground);
        rt::spawn(self.clone().recover_pending_requests()).detach();
        if let Some(turn_id) = &turn_id {
            self.emit(
                Some(turn_id),
                None,
                RuntimeEventBody::TurnCompleted(TurnCompletedPayload {
                    error_message: Some(message.to_owned()),
                    token_usage,
                    ..TurnCompletedPayload::new(RuntimeTurnState::Failed)
                }),
            );
            // The failure was the turn's, not the session's: OpenCode's session lives on, and so does any run in the background, which the roster
            // reads as interrupted, and the thread's commands refuse, while the session reads `error`. So it goes back to `ready`, as Claude's and
            // Grok's do after every settled turn; the turn stays `failed`, and the `runtime.error` the frame raised keeps the reason on the timeline.
            self.emit(Some(turn_id), None, session_ready("turn:failed"));
        }
    }

    // --- requests ---

    /// Answer a permission card. The card is settled even when the provider has already forgotten the request (an abort orphans it: fixtures README
    /// observation 11); any other failure leaves it open.
    pub fn respond_to_approval(self: &Rc<Self>, request_id: &str, decision: ApprovalDecision, options: ApprovalResponseOptions) -> Promise<Result<()>> {
        let (this, request_id) = (self.clone(), request_id.to_owned());
        rt::spawn(async move {
            let reply = to_open_code_permission_reply(decision);
            // A redirect rejects WITH a message: OpenCode hands it to the model as the user's correction and keeps the loop going for the steer that
            // follows, where a bare reject stops the loop as a refusal of the work. A child session's request gets the user's own words: no steer
            // reaches it.
            let rejected = reply == OpenCodePermissionReply::Reject;
            let feedback = if rejected { approval_feedback_text(options.feedback.as_deref()) } else { None };
            let message = feedback.or_else(|| (rejected && options.redirect == Some(true)).then(|| APPROVAL_REDIRECT_MESSAGE.to_owned()));
            let mut body = json!({ "reply": reply });
            if let Some(message) = message {
                body["message"] = message.into();
            }
            let options = OpenCodeRequestOptions::new(AGENT_HOST_DEADLINES.submit_ms).body(&body);
            // One the provider already forgot (an abort orphans the request: fixtures README observation 11) settles the card locally.
            forgotten_is_ok(this.client.post::<Value>(&open_code_routes::permission_reply(&request_id), options).await)?;
            this.state.borrow_mut().resolved_request_ids.insert(request_id.clone());
            this.close_permission(&request_id, Some(decision));
            Ok(())
        })
    }

    fn close_permission(&self, request_id: &str, decision: Option<ApprovalDecision>) {
        let events = {
            let mut state = self.state.borrow_mut();
            let mut out = NormalizerEmitter::new(&state, &self.normalize_context());
            emit_terminal_permission(&mut state, request_id, decision, None, &mut out, false);
            out.events
        };
        self.emit_all(events);
    }

    fn close_question(&self, request_id: &str, answers: Option<&[Vec<String>]>) {
        let events = {
            let mut state = self.state.borrow_mut();
            let mut out = NormalizerEmitter::new(&state, &self.normalize_context());
            emit_terminal_question(&mut state, request_id, answers, None, &mut out, false);
            out.events
        };
        self.emit_all(events);
    }

    /// Full access answers every ask **`once`**, never `always` (§4.3): an `always` is stored per directory and fixture 04 shows it silencing the ask
    /// in a brand-new session on the same server, which would widen a supervised thread sharing this project's server.
    async fn auto_reply_once(self: Rc<Self>, request: OpenCodePermissionRequest, raw: Value) {
        let options = OpenCodeRequestOptions::new(AGENT_HOST_DEADLINES.submit_ms).body(&json!({ "reply": "once" }));
        let Err(error) = self.client.post::<Value>(&open_code_routes::permission_reply(&request.id), options).await else { return };
        let thread_id = self.state.borrow().thread_id.clone();
        self.deps.ctx.logger.warn(
            "opencode auto-approval failed; falling back to the card",
            Some(json!({ "threadId": thread_id, "requestId": request.id, "error": error.message() }).into()),
        );
        if self.closed.get() {
            // The stop settled every card it knew of; a card now would outlive it.
            return;
        }
        // Fall back to the dialog, built by exactly the code the supervised path uses and never answered `once` again; after an interrupt, held for
        // the server's word on its asker like any request (`open_permission_card`).
        let result = {
            let mut state = self.state.borrow_mut();
            state.auto_replied_request_ids.shift_remove(&request.id);
            state.resolved_request_ids.shift_remove(&request.id);
            open_permission_card(&mut state, &request, &raw, &self.normalize_context())
        };
        self.apply(result);
    }

    /// A request that reached the thread while an interrupt was ending its runs, or after one before any run has said `busy` (`holds_requests` in
    /// `normalize.rs`). Its asker may be one the abort ended (its frame reached the stream late) or one the abort never reached, which waits on it
    /// for good unless it is shown. So once every abort in flight is over, a failed Stop's end's too (`aborts_settled`), the server is asked
    /// (`asker_waits`): a request whose asker still waits is shown as any would be (`open_held_request`); one whose asker is gone writes no card and
    /// is rejected on the wire, which releases what an older server kept listed (fixtures README observation 11). A request answered elsewhere
    /// meanwhile is dropped from the hold by its terminal frame, and nothing is done here.
    async fn judge_held_request(self: Rc<Self>, held: OpenCodeHeldRequest, raw: Value) {
        let request_id = held.request_id();
        let dropped = || self.closed.get() || !self.state.borrow().held_request_ids.contains(request_id);
        let mut round = 0;
        loop {
            // The abort is what ends an asker: ask only once every abort is over.
            self.aborts_settled().await;
            if dropped() {
                return;
            }
            let interrupts_before = self.interrupts_begun.get();
            let waits = self.asker_waits(&held).await;
            if dropped() {
                return;
            }
            // An interrupt that began while the server answered, under way still or already over, may have ended the asker: that answer is stale.
            if self.interrupts_begun.get() != interrupts_before && round < 2 {
                round += 1;
                continue;
            }
            self.state.borrow_mut().held_request_ids.shift_remove(request_id);
            if waits {
                let result = open_held_request(&mut self.state.borrow_mut(), &held, &raw, &self.normalize_context());
                self.apply(result);
                return;
            }
            // Nothing waits on it: no card, and its closing frame writes no row.
            let thread_id = {
                let mut state = self.state.borrow_mut();
                state.emitted_terminal_request_ids.insert(request_id.to_owned());
                state.thread_id.clone()
            };
            self.deps.ctx.logger.info(
                "opencode request after an interrupt: its asker is gone; rejecting it",
                Some(json!({ "threadId": thread_id, "requestId": request_id, "sessionId": held.session_id() }).into()),
            );
            self.reject_on_the_wire(held.r#type(), request_id).await;
            return;
        }
    }

    /// Whether a held request's asker still waits on it, on the server's word alone. Gone when the server no longer lists the request (1.18.32 drops
    /// an ask whose fiber an abort interrupted: fixtures README observation 29) or when the asker's session runs nothing, so nothing can wait on it:
    /// an older server keeps such an ask listed (fixture 06), idle. A read that fails decides nothing: the request is shown unless the other read
    /// says its asker is gone. Shown, it is a card the user answers (a reply to a gone request settles locally: `respond_to_approval`,
    /// `respond_to_user_input`), never a reject sent on their behalf without the server's word, which 1.18.32 applies to every other ask of that
    /// session too (`Permission.reply`).
    async fn asker_waits(&self, held: &OpenCodeHeldRequest) -> bool {
        let route = match held.r#type() {
            OpenCodeHeldRequestType::Permission => open_code_routes::PERMISSIONS,
            OpenCodeHeldRequestType::Question => open_code_routes::QUESTIONS,
        };
        let listed = self.client.get::<Value>(route, OpenCodeRequestOptions::new(2_000));
        let statuses = self.read_session_statuses();
        let (listed, statuses) = (listed.await, statuses.await);
        if let Ok(Value::Array(rows)) = &listed
            && !rows.iter().any(|row| get_str(row, &["id"]) == Some(held.request_id()))
        {
            return false;
        }
        statuses.is_none_or(|statuses| runs_in(&statuses, held.session_id()))
    }

    /// A child whose run the adapter ended reported that it goes on (`report_child_run` in `normalize.rs`). Once every abort that may end it is over
    /// (every interrupt, and the descendant abort a failed Stop's end sends: `aborts_settled`), the server says whether its session still runs, and
    /// check `check_id` settles it (`settle_child_survival`): a survivor is relaunched. A read that fails relaunches it too: never let a deploy kill
    /// running work.
    async fn judge_child_survival(self: Rc<Self>, child_id: String, check_id: i64) {
        let mut round = 0;
        loop {
            self.aborts_settled().await;
            if self.closed.get() {
                return;
            }
            let interrupts_before = self.interrupts_begun.get();
            let statuses = self.read_session_statuses().await;
            if self.closed.get() {
                return;
            }
            // An abort that began while the server answered (a Stop's, or a failed Stop's end's) may have ended the child: that answer is stale.
            if self.interrupts_begun.get() != interrupts_before && round < 2 {
                round += 1;
                continue;
            }
            let running = statuses.is_none_or(|statuses| runs_in(&statuses, &child_id));
            let events = settle_child_survival(&mut self.state.borrow_mut(), &child_id, check_id, running, &self.normalize_context());
            self.emit_all(events);
            return;
        }
    }

    /// `GET /session/status`, or `None` when the server cannot say.
    fn read_session_statuses(&self) -> Promise<Option<Map<String, Value>>> {
        let map = self.client.get::<Value>(open_code_routes::SESSION_STATUS, OpenCodeRequestOptions::new(2_000));
        rt::spawn(async move {
            match map.await {
                Ok(Value::Object(map)) => Some(map),
                _ => None,
            }
        })
    }

    /// Release a request nobody will answer: a permission `reject`, a question's reject route.
    async fn reject_on_the_wire(&self, kind: OpenCodeHeldRequestType, request_id: &str) {
        let options = OpenCodeRequestOptions::new(2_000);
        let _ = match kind {
            OpenCodeHeldRequestType::Permission => {
                self.client.post::<Value>(&open_code_routes::permission_reply(request_id), options.body(&json!({ "reply": "reject" })))
            }
            OpenCodeHeldRequestType::Question => self.client.post::<Value>(&open_code_routes::question_reject(request_id), options),
        }
        .await;
    }

    /// Re-open anything `GET /permission` and `GET /question` still hold that we are not tracking, and close anything we track that the server has
    /// already forgotten. Best effort; a failure only shrinks the sweep.
    async fn recover_pending_requests(self: Rc<Self>) {
        if self.closed.get() {
            return;
        }
        let permissions = self.client.get::<Value>(open_code_routes::PERMISSIONS, OpenCodeRequestOptions::new(2_000));
        let questions = self.client.get::<Value>(open_code_routes::QUESTIONS, OpenCodeRequestOptions::new(2_000));
        let (permissions, questions) = (permissions.await, questions.await);
        // The ids this thread's sessions have open. `None`: a row that is no row ends the sweep.
        let live = |rows: Result<Value>| -> Option<HashSet<String>> {
            let Ok(Value::Array(rows)) = rows else { return Some(HashSet::new()) };
            if rows.iter().any(Value::is_null) {
                return None;
            }
            let state = self.state.borrow();
            let related = rows.iter().filter(|row| get_str(row, &["sessionID"]).is_some_and(|id| state.related_session_ids.contains(id)));
            Some(related.filter_map(|row| get_str(row, &["id"]).map(str::to_owned)).collect())
        };
        let (Some(live_permissions), Some(live_questions)) = (live(permissions), live(questions)) else { return };
        let pending: Vec<String> = self.state.borrow().pending_permissions.keys().cloned().collect();
        for request_id in pending.iter().filter(|id| !live_permissions.contains(*id)) {
            self.close_permission(request_id, None);
        }
        let pending: Vec<String> = self.state.borrow().pending_questions.keys().cloned().collect();
        for request_id in pending.iter().filter(|id| !live_questions.contains(*id)) {
            self.close_question(request_id, None);
        }
    }

    /// A request event from a session we have not yet linked to this thread. Walk `parentID` up to 32 steps.
    ///
    /// **Every** retry chain is capped, asked-events included. T3 could retry an ask forever because its server was per *thread*, so a foreign
    /// session's frame could not appear; Orquester's server is per **project** (§3.2), so every thread's `GET /event` sees every co-tenant thread's
    /// frames. An uncapped chain therefore meant: thread B opens an approval card, thread A polls `GET /session/{B}` every 5 s **for the rest of its
    /// life**, one live chain per foreign ask, with a map key that is never released.
    ///
    /// A root whose id is not ours is a definitive answer (that ask belongs to another thread), so it gives up at once rather than retrying at all.
    async fn resolve_ancestry(self: Rc<Self>, session_id: String, raw: OpenCodeRawEvent) {
        let key = format!("{}:{session_id}", raw.r#type);
        let terminal = raw.r#type != "permission.asked" && raw.r#type != "question.asked";
        let limit = if terminal { ANCESTRY_TERMINAL_MAX_ATTEMPTS } else { ANCESTRY_ASKED_MAX_ATTEMPTS };
        loop {
            let attempt = self.ancestry_attempts.borrow().get(&key).copied().unwrap_or(0);
            if attempt >= limit {
                break;
            }
            self.ancestry_attempts.borrow_mut().insert(key.clone(), attempt + 1);

            let outcome = self.resolve_session_root(&session_id).await;
            if self.closed.get() {
                break;
            }
            match outcome {
                SessionRoot::Descendant => {
                    self.ancestry_attempts.borrow_mut().shift_remove(&key);
                    let mut result = normalize_open_code_event(&mut self.state.borrow_mut(), &raw, &self.normalize_context());
                    result.signals.retain(|signal| !matches!(signal, NormalizerSignal::AncestryProbe { .. }));
                    self.apply(result);
                    return;
                }
                // A fully-walked tree with a different root: retrying cannot change it.
                SessionRoot::Foreign => break,
                // The walk could not complete (a transient read, a session not yet visible). Back off and try again, within the cap.
                SessionRoot::Unknown => self.backoff(backoff_ms(attempt, 250, 5_000)).await,
            }
            if self.closed.get() {
                break;
            }
        }
        self.ancestry_attempts.borrow_mut().shift_remove(&key);
    }

    /// Walk a session's `parentID` chain.
    async fn resolve_session_root(&self, candidate: &str) -> SessionRoot {
        let mut seen: HashSet<String> = HashSet::new();
        let mut session_id = candidate.to_owned();
        for _ in 0..32 {
            {
                let mut state = self.state.borrow_mut();
                if state.related_session_ids.contains(&session_id) {
                    add_related(&mut state, candidate);
                    return SessionRoot::Descendant;
                }
            }
            if !seen.insert(session_id.clone()) {
                return SessionRoot::Unknown;
            }
            let info = self.client.get::<Value>(&open_code_routes::session(&session_id), OpenCodeRequestOptions::new(2_000)).await;
            match info.as_ref().map(|info| get_str(info, &["parentID"])) {
                Ok(Some(parent_id)) => session_id = parent_id.to_owned(),
                // The chain ended at a root that is not ours: a co-tenant thread's session on this project's shared server.
                Ok(None) => return SessionRoot::Foreign,
                // A confirmed 404 is an answer: that session does not exist here.
                Err(error) => return if is_open_code_not_found(error) { SessionRoot::Foreign } else { SessionRoot::Unknown },
            }
        }
        SessionRoot::Unknown
    }

    /// Answer a question card; no `answers` at all rejects it (`/dismiss`). Settled as [`Self::respond_to_approval`] settles.
    pub fn respond_to_user_input(self: &Rc<Self>, request_id: &str, answers: Map<String, Value>) -> Promise<Result<()>> {
        let (this, request_id) = (self.clone(), request_id.to_owned());
        rt::spawn(async move {
            let request = this.state.borrow().pending_questions.get(&request_id).cloned();
            let given = (!answers.is_empty()).then(|| to_question_answers(request.as_ref(), &answers));
            let options = OpenCodeRequestOptions::new(AGENT_HOST_DEADLINES.submit_ms);
            let sent = match &given {
                // `POST /question/{id}/reject` works and is what `/dismiss` wants; T3 never calls it (fixtures README observation, question notes).
                None => this.client.post::<Value>(&open_code_routes::question_reject(&request_id), options),
                Some(answers) => {
                    this.client.post::<Value>(&open_code_routes::question_reply(&request_id), options.body(&json!({ "answers": answers })))
                }
            };
            forgotten_is_ok(sent.await)?;
            this.state.borrow_mut().resolved_request_ids.insert(request_id.clone());
            this.close_question(&request_id, given.as_deref());
            Ok(())
        })
    }

    /// §4.1 "settle before interrupt". Every pending approval and user-input request is resolved with `cancel` and emitted **before** the interrupt
    /// reaches the provider. Two reasons, both load-bearing: a transport that answers server requests inline is blocked by an open prompt, and
    /// (proven by fixture 06) an aborted turn leaves its request **open forever** in `GET /permission`, so without this the next recovery sweep
    /// re-opens a card for a turn that no longer exists.
    ///
    /// *differs from T3:* the reject is also sent to the server, not only emitted locally, so the orphan is actually released rather than merely
    /// ignored.
    async fn settle_pending_requests(&self) {
        let (permissions, questions, events) = {
            let mut state = self.state.borrow_mut();
            let permissions: Vec<String> = state.pending_permissions.keys().cloned().collect();
            let questions: Vec<String> = state.pending_questions.keys().cloned().collect();
            let mut out = NormalizerEmitter::new(&state, &self.normalize_context());
            // Withdrawn: nobody answered these cards: "Request cancelled" / "Question cancelled", never "Approval resolved" / "User input submitted".
            for request_id in &permissions {
                state.resolved_request_ids.insert(request_id.clone());
                emit_terminal_permission(&mut state, request_id, Some(ApprovalDecision::Cancel), None, &mut out, true);
            }
            for request_id in &questions {
                state.resolved_request_ids.insert(request_id.clone());
                emit_terminal_question(&mut state, request_id, None, None, &mut out, true);
            }
            (permissions, questions, out.events)
        };
        self.emit_all(events);
        let reject = |kind: OpenCodeHeldRequestType| {
            move |request_id: String| async move {
                self.reject_on_the_wire(kind, &request_id).await;
                Ok(())
            }
        };
        for_each_limited(permissions, 8, reject(OpenCodeHeldRequestType::Permission)).await;
        for_each_limited(questions, 8, reject(OpenCodeHeldRequestType::Question)).await;
    }

    /// The ruleset this session sends, with the `<name>_*` rule of each of `denied`.
    fn ruleset(&self, denied: &[String]) -> OpenCodePermissionRuleset {
        let runtime_mode = self.state.borrow().runtime_mode;
        permission_ruleset(runtime_mode, self.isolate_session_tools, self.session_tools.as_ref(), denied)
    }

    /// §12.1, again at every turn start (a reused session's too): a denied server whose name another server's extends is denied by its DISCONNECT
    /// alone (no `<name>_*` rule), and anything that reconnects it on the shared instance (a reload, another registration) would undeny it, so the
    /// disconnect is re-asserted (idempotent). One that cannot be disconnected now takes its rule after all (fail closed), sent with the session's
    /// ruleset; a failure to send it fails the turn.
    async fn reassert_denials(&self) -> Result<()> {
        if self.denied_servers.is_empty() {
            return Ok(());
        }
        let mut added = resolve_denials(&self.client, &self.denied_servers, &self.deps.ctx).await;
        let mut denied_rules = self.denied_rules.borrow().clone();
        added.retain(|name| !denied_rules.contains(name));
        if added.is_empty() {
            return Ok(());
        }
        denied_rules.extend(added);
        let body = UpdateSessionBody { permission: self.ruleset(&denied_rules) };
        let options = OpenCodeRequestOptions::new(AGENT_HOST_DEADLINES.session_open_ms).body(&body);
        self.client.patch::<Value>(&open_code_routes::session(&self.session_id()), options).await?;
        // Recorded only once OpenCode has it: a failed send is tried again at the next turn start.
        self.denied_rules.replace(denied_rules);
        Ok(())
    }

    // --- turns ---

    /// Send a prompt, or dispatch the native command it names (§4.6.5(c)). While a turn is active this is a STEER: the prompt joins the running turn
    /// and its id is the answer's (§4.1). A new turn is named by the client-minted OpenCode id of the prompt that opens it. The answer's
    /// `resume_cursor` is always there.
    pub fn send_turn(self: &Rc<Self>, input: SendTurnInput) -> Promise<Result<SendTurnResult>> {
        rt::spawn(self.clone().run_turn(input))
    }

    async fn run_turn(self: Rc<Self>, input: SendTurnInput) -> Result<SendTurnResult> {
        let selection =
            input.model_selection.unwrap_or_else(|| ModelSelection { model: self.last_model_slug.borrow().clone(), ..ModelSelection::default() });
        let Some(model) = parse_open_code_model_slug(&selection.model) else {
            return Err(Error::new("OpenCode model selection must use the 'provider/model' format."));
        };
        self.last_model_slug.replace(selection.model.clone());
        // A model switch moves the meter's denominator with it; a model the catalogue never described clears it, so the ring disappears rather than
        // measuring against the previous model's window.
        self.state.borrow_mut().context_max_tokens = self.context_limits.get(&selection.model).copied();

        let (file_parts, path_lines) = self.split_attachments(&input.attachments).await?;
        let text = append_attachment_path_lines(str16::trim(&input.input), &path_lines, None);
        if text.is_empty() && file_parts.is_empty() {
            return Err(Error::new("OpenCode turns require text input or at least one attachment."));
        }
        self.reassert_denials().await?;

        // §4.6.5(c): a prompt matching `^/name( args)?$` whose name is in a FRESHLY fetched `command.list` is dispatched natively; a name that is not
        // in the list falls through to an ordinary prompt.
        let command = re!(r"^\/([^\s/]+)(?:\s+([\s\S]*))?$").exec(&text);
        let command = command.map(|found| (found.get(1).unwrap_or_default().to_owned(), found.get(2).unwrap_or_default().to_owned()));
        let native_command = match command {
            Some((name, arguments)) => self.lookup_command(&name).await.then_some((name, arguments)),
            None => None,
        };

        let this = self.clone();
        let interaction_mode = input.interaction_mode;
        self.prompt_lock.run(move || async move { this.submit_turn(selection, model, interaction_mode, text, file_parts, native_command).await }).await
    }

    /// [`Self::send_turn`] from the prompt lock on. `native_command`: its name and arguments.
    async fn submit_turn(
        self: &Rc<Self>,
        selection: ModelSelection,
        model: PromptAsyncModel,
        interaction_mode: InteractionMode,
        text: String,
        parts: Vec<OpenCodePartInput>,
        native_command: Option<(String, String)>,
    ) -> Result<SendTurnResult> {
        // A Stop under way, from its first step, the withdrawn cards, ends before a prompt opens a turn it would otherwise abort unannounced.
        self.interrupts_settled().await;
        if self.closed.get() {
            return Err(Error::new("OpenCode session is closed."));
        }

        // A sendTurn while a turn is active is a STEER: OpenCode queues the prompt into the running session, so the active turn id is reused (§4.1
        // "Steering"), a turn a background answer woke included, whose run the prompt joins as it would any. A new turn is NAMED by the OpenCode id of
        // the prompt that opens it (OpenCode keeps a client-minted `messageID` verbatim: fixtures README observations 8 and 15), so the id the fold
        // keeps is the provider's own and a rewind finds the turn again in `GET /session/:id/message`, across a host restart too (§5.5).
        let message_id = mint_open_code_message_id(rt::time::now_ms());
        let steering_turn_id = {
            let mut state = self.state.borrow_mut();
            let steering_turn_id = state.active_turn_id.clone();
            if steering_turn_id.is_some() && steering_turn_id == state.failed_stop_turn_id {
                // A steer into the turn a failed Stop left running is the user taking it back: that Stop is over. The run's end completes the turn as
                // any (its children run on), and a later Stop is a fresh one, even if the server refuses this prompt, which leaves the run going as
                // it was.
                end_interruption(&mut state);
            }
            // Claimed before it is sent: a reply to it is this turn's, never one the server started on its own (`claim_reply`).
            claim_prompt(&mut state, &message_id);
            steering_turn_id
        };
        let turn_id = steering_turn_id.clone().unwrap_or_else(|| message_id.clone());
        let agent = selected_option(&selection, "agent").or_else(|| (interaction_mode == InteractionMode::Plan).then(|| "plan".to_owned()));
        let variant = selected_option(&selection, "variant");

        let prior_reconciliation = self.state.borrow().pending_idle_reconciliation.clone();
        let prior_idle = prior_reconciliation.map(|prior| {
            let prior = prior.borrow();
            OpenCodeAdmissionIdle { turn_id: prior.turn_id.clone(), raw: prior.raw.clone() }
        });
        self.cancel_idle_reconciliation();

        let admission = {
            let mut state = self.state.borrow_mut();
            // Read before the turn opens, which may start a wait for a new busy: a steer the server refuses restores it (`rollback_admission`).
            let prior_awaiting_busy = state.awaiting_busy_after_interruption;
            let generation = if steering_turn_id.is_none() {
                open_turn(&mut state, &turn_id)
            } else {
                // A steer joins the running turn: a new admission generation, the turn's usage and its wait kept.
                state.prompt_generation += 1;
                state.last_session_error_message = None;
                state.prompt_generation
            };
            let admission = Rc::new(RefCell::new(OpenCodePromptAdmission {
                generation,
                turn_id: turn_id.clone(),
                message_id: message_id.clone(),
                requires_message_receipt: native_command.is_some(),
                prior_idle,
                prior_awaiting_busy,
                ..OpenCodePromptAdmission::default()
            }));
            state.prompt_admission = Some(admission.clone());
            state.active_agent = agent.clone();
            state.active_variant = variant.clone();
            if let Some(usage) = &mut state.turn_token_usage {
                usage.prompt_message_ids.insert(message_id.clone());
            }
            admission
        };

        self.update_record(|record| {
            record.status = ProviderSessionStatus::Running;
            record.active_turn_id = Some(turn_id.clone());
            record.model = Some(selection.model.clone());
            record.last_error = None;
        });
        if steering_turn_id.is_none() {
            let payload = TurnStartedPayload { model: Some(selection.model), effort: variant.clone() };
            self.emit(Some(&turn_id), None, RuntimeEventBody::TurnStarted(payload));
        }

        let submitted = match native_command {
            Some((command, arguments)) => {
                let model = format!("{}/{}", model.provider_id, model.model_id);
                self.submit_command(SessionCommandBody { message_id, command, arguments, model, agent, variant, parts }, &admission).await
            }
            None => self.submit_prompt(message_id, model, agent, variant, text, parts).await,
        };
        if let Err(error) = submitted {
            self.rollback_admission(&admission, steering_turn_id.is_some(), &error);
            return Err(error);
        }

        admission.borrow_mut().accepted = true;
        if admission.borrow().message_observed {
            self.settle_admission(&admission);
        } else {
            self.recover_admission(admission);
        }
        Ok(SendTurnResult { turn_id, resume_cursor: Some(self.resume_cursor().to_value()) })
    }

    async fn submit_prompt(
        &self,
        message_id: String,
        model: PromptAsyncModel,
        agent: Option<String>,
        variant: Option<String>,
        text: String,
        parts: Vec<OpenCodePartInput>,
    ) -> Result<()> {
        // OpenCode appends this after its own agent/provider prompts. The "Orquester" block (design 2026-10-14 §1.4) rides the same field: OpenCode
        // keeps it on the message's `system`, never in its parts.
        let instructions = build_runtime_instructions(&format!("{}/{}", model.provider_id, model.model_id));
        let system = with_session_tool_instructions(&instructions, self.session_tools.as_ref(), &text);
        let text = (!text.is_empty()).then_some(OpenCodePartInput::Text { text });
        let body = PromptAsyncBody { message_id, model, agent, variant, system: Some(system), parts: text.into_iter().chain(parts).collect() };
        // `prompt_async` answers 204 with an empty body: nothing in the response identifies the turn, which is why the client-minted `messageID` is
        // load-bearing (fixtures README observation 8).
        let options = OpenCodeRequestOptions::new(AGENT_HOST_DEADLINES.submit_ms).body(&body);
        self.client.post::<Value>(&open_code_routes::prompt_async(&self.session_id()), options).await?;
        Ok(())
    }

    /// `session.command` is **blocking** (4.5 s in fixture 11) and returns the finished assistant message, so it is bounded by the user-message
    /// receipt rather than the submit cap. Its `command.executed.messageID` is the *assistant* id, never the minted user one.
    async fn submit_command(&self, body: SessionCommandBody, admission: &Rc<RefCell<OpenCodePromptAdmission>>) -> Result<()> {
        let receipt: Deferred<()> = Deferred::new();
        let (watched, received) = (admission.clone(), receipt.clone());
        let watcher = rt::time::set_interval(25, move || {
            if watched.borrow().message_observed {
                received.resolve(());
            }
        })
        .unref();
        // The call blocks for the whole generation, so the deadline is the liveness window, not the submit cap.
        let options = OpenCodeRequestOptions::new(COMPACTION_TIMEOUT_MS).body(&body);
        let answered = self.client.post::<Value>(&open_code_routes::command(&self.session_id()), options);
        let answered = rt::spawn(async move { answered.await.map(|_| ()) });
        let received = with_deadline(
            async move {
                receipt.promise().await;
                Ok(())
            },
            // The signal frees the 10 s timer with the session.
            DeadlineOptions::new("opencode session.command receipt", AGENT_HOST_DEADLINES.submit_ms).signal(self.pump_abort.signal()),
        );
        let submitted = rt::promise::race([answered, received]).await;
        watcher.clear();
        submitted
    }

    fn rollback_admission(self: &Rc<Self>, admission: &Rc<RefCell<OpenCodePromptAdmission>>, steering: bool, error: &Error) {
        {
            let mut state = self.state.borrow_mut();
            if state.prompt_admission.take_if(|current| Rc::ptr_eq(current, admission)).is_none() {
                return;
            }
        }
        let admission = admission.borrow().clone();
        let turn_id = Some(admission.turn_id.as_str());
        if steering {
            // A failed steer must not kill the turn that is still running.
            self.state.borrow_mut().awaiting_busy_after_interruption = admission.prior_awaiting_busy;
            if let Some(idle) = admission.idle_during_admission.or(admission.prior_idle) {
                self.schedule_idle_reconciliation(&idle.turn_id, idle.raw);
            }
            self.emit(turn_id, None, warning("OpenCode refused the steering message.", error.message().into()));
            return;
        }
        let message = error.message();
        let token_usage = {
            let mut state = self.state.borrow_mut();
            let token_usage = take_turn_token_usage(&mut state, false);
            close_turn(&mut state);
            token_usage
        };
        self.update_record(|record| {
            record.status = ProviderSessionStatus::Ready;
            record.active_turn_id = None;
        });
        self.emit(
            turn_id,
            None,
            RuntimeEventBody::TurnCompleted(TurnCompletedPayload {
                error_message: Some(message.to_owned()),
                token_usage: Some(token_usage),
                ..TurnCompletedPayload::new(RuntimeTurnState::Failed)
            }),
        );
        let class = if error.is::<OpenCodeHttpError>() { RuntimeErrorClass::ProviderError } else { RuntimeErrorClass::TransportError };
        self.emit(turn_id, None, RuntimeEventBody::RuntimeError(RuntimeErrorPayload::new(message, class)));
    }

    /// Whether the server has a command of this name. A failed catalogue lookup falls through to an ordinary prompt: the CLI decides what a slash
    /// command means (§4.6.5(c)).
    async fn lookup_command(&self, name: &str) -> bool {
        if name.is_empty() {
            return false;
        }
        let rows = self.client.get::<Value>(open_code_routes::COMMANDS, OpenCodeRequestOptions::new(AGENT_HOST_DEADLINES.submit_ms)).await;
        let Ok(Value::Array(rows)) = rows else { return false };
        // A null row before it fails the lookup, as a bad catalogue does.
        rows.iter().take_while(|row| !row.is_null()).any(|row| get_str(row, &["name"]) == Some(name))
    }

    /// Split the refs into what OpenCode ingests natively (the four image mimes, `text/*` and `application/pdf` under the cap, as `file` parts the
    /// server reads off this host's disk) and what rides as a path line in the text (§4.1, §4.5). A ref whose path cannot be resolved fails the turn,
    /// as it does for Claude, Codex and Grok: a silently vanished file is the bug this removes.
    async fn split_attachments(&self, attachments: &[AttachmentRef]) -> Result<(Vec<OpenCodePartInput>, Vec<AttachmentPathLine>)> {
        let mime_of = |attachment: &AttachmentRef| attachment.mime_type().map(|mime| str16::trim(mime).to_lowercase()).unwrap_or_default();
        let native = |attachment: &AttachmentRef| {
            let mime = mime_of(attachment);
            attachment.size_bytes().unwrap_or(0) <= NATIVE_FILE_PART_MAX_BYTES
                && (NATIVE_IMAGE_MIMES.contains(&mime.as_str()) || mime.starts_with("text/") || mime == "application/pdf")
        };
        let (mut parts, mut path_lines) = (vec![], vec![]);
        let thread_id = self.state.borrow().thread_id.clone();
        for planned in plan_attachments(attachments, native, None) {
            let absolute = self.deps.ctx.resolve_attachment_path(&thread_id, planned.attachment.id()).await?;
            if !planned.native {
                path_lines.push(AttachmentPathLine { name: planned.path_label, path: absolute });
                continue;
            }
            parts.push(OpenCodePartInput::File {
                mime: mime_of(planned.attachment),
                filename: planned.attachment.name().to_owned(),
                url: rt::url::path_to_file_url(&absolute).href().to_owned(),
            });
        }
        Ok((parts, path_lines))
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
        rt::spawn(self.clone().run_interrupt(turn_id.map(str::to_owned)))
    }

    async fn run_interrupt(self: Rc<Self>, turn_id: Option<String>) -> Result<()> {
        // An interrupt already under way (another Stop, a failed admission's abort) ends what it reaches first; this one then acts on the thread as it
        // stands, turn-scoped as ever.
        self.interrupts_settled().await;
        let target = {
            let state = self.state.borrow();
            if turn_id.is_some() && state.active_turn_id != turn_id {
                return Ok(());
            }
            let target = turn_id.or_else(|| state.active_turn_id.clone());
            if target.is_some() && state.interrupted_turn_id == target && state.failed_stop_turn_id != target {
                return Ok(());
            }
            target
        };

        // One interrupt from its first step: an ask that reaches the thread while the parked cards are withdrawn below is judged after the abort too.
        self.as_interrupt(async {
            // Settle first: see `settle_pending_requests`.
            self.settle_pending_requests().await;

            self.cancel_idle_reconciliation();
            let cancellation = Rc::new(RefCell::new(OpenCodeCancellation { turn_id: target.clone(), deferred_idle: false }));
            {
                let mut state = self.state.borrow_mut();
                if target.is_some() {
                    state.interrupted_turn_id = target.clone();
                }
                state.failed_stop_turn_id = None;
                state.reconcile_idle_status = true;
                state.awaiting_busy_after_interruption = false;
                if let Some(admission) = &state.prompt_admission {
                    admission.borrow_mut().cancelled = true;
                }
                state.cancellation = Some(cancellation.clone());
            }
            let ended = self.abort_run(target.as_deref(), &cancellation).await;
            self.state.borrow_mut().cancellation.take_if(|current| Rc::ptr_eq(current, &cancellation));
            ended
        })
        .await
    }

    /// The Stop's abort, and what it then does.
    async fn abort_run(&self, target: Option<&str>, cancellation: &Rc<RefCell<OpenCodeCancellation>>) -> Result<()> {
        if let Err(error) = self.abort_session(AGENT_HOST_DEADLINES.submit_ms, None).await {
            // The abort's request failed. If the stream has already said the run is over (its idle came while the request was pending) the Stop did
            // its work: it ends the turn below as any Stop does. Otherwise the turn is still the thread's, and the user's next Stop of it tries again
            // rather than finding it interrupted.
            if !cancellation.borrow().deferred_idle {
                let mut state = self.state.borrow_mut();
                if target.is_some() && state.active_turn_id.as_deref() == target {
                    state.failed_stop_turn_id = target.map(str::to_owned);
                }
                return Err(error);
            }
        }
        self.abort_descendants(None).await;
        self.settle_stop(target);
        Ok(())
    }

    /// The run of a turn whose Stop failed is over (its idle came, or the server's status says so: Machine 2): the turn ends as that Stop would have
    /// ended it (`settle_stop`), then its children are aborted on the server, as the Stop would have. And that end is the idle after the interrupt
    /// (`idle_after_interrupt`): nothing of that run follows it, so the next `busy` is a new run's (`end_interruption_at_new_run`). An idle frame
    /// counts only while the interruption lingers or an interrupt is under way (`note_idle_after_interrupt`), and this one came while the stopped turn
    /// was still the thread's: a lone `session.idle` (1.18.5's abort shape) or a reconnect's status poll is the only word there is, and left uncounted
    /// it kept the next woken run dropped and took the next turn's own abort for the Stop's echo. A turn the user took back by a steer is no longer
    /// the failed Stop's (`send_turn`), and ends as any turn does.
    ///
    /// Unlike a Stop's, this abort comes after the children are closed, and outside `as_interrupt`: it counts as an interrupt that begins
    /// (`interrupts_begun`), and the judges wait for it (`descendant_aborts`, `aborts_settled`). A report of a child it is aborting, or an ask of one,
    /// that arrives meanwhile is judged once it is over, or asked about again, when the server answered while it began. Judged at once, the server's
    /// `busy` from before that abort relaunched the child for a moment, until the abort's own frames ended it again, and showed a card for an ask it
    /// then ended.
    fn end_failed_stop_turn(self: &Rc<Self>, turn_id: &str) {
        self.state.borrow_mut().failed_stop_turn_id = None;
        self.cancel_idle_reconciliation();
        self.settle_stop(Some(turn_id));
        self.state.borrow_mut().idle_after_interrupt = true;
        self.interrupts_begun.set(self.interrupts_begun.get() + 1);
        let aborting = Deferred::new();
        self.descendant_aborts.borrow_mut().push(aborting.promise());
        let this = self.clone();
        rt::spawn(async move {
            this.abort_descendants(None).await;
            // Out of the set before it settles: a judge that wakes finds it gone.
            this.descendant_aborts.borrow_mut().retain(|other| !other.ptr_eq(&aborting.promise()));
            aborting.resolve(());
        })
        .detach();
    }

    /// What a Stop does once its abort took: every child closed and the turn `turn.aborted`, the session back to `ready`.
    ///
    /// §6.2: "`/interrupt` is also the only way to stop background work, and it stops all of it. It is addressed to the SESSION, not to a turn, so it
    /// is valid with no turn running." The descendant abort before this already killed the children provider-side; closing their roster rows is what
    /// lets `background_liveness` drop to null: without it the client's Stop button stays on "Stopping…" forever. Runs on EVERY interrupt, with or
    /// without an active turn, and is idempotent.
    fn settle_stop(&self, target: Option<&str>) {
        self.close_child_agents("interrupted", CloseChildAgentsScope::All);
        let token_usage = take_turn_token_usage(&mut self.state.borrow_mut(), false);
        if target.is_some() && self.state.borrow().active_turn_id.as_deref() == target {
            {
                let mut state = self.state.borrow_mut();
                close_turn(&mut state);
                state.prompt_admission = None;
            }
            self.update_record(|record| {
                record.status = ProviderSessionStatus::Ready;
                record.active_turn_id = None;
            });
            let payload = TurnAbortedPayload { reason: "interrupted".to_owned(), token_usage: Some(token_usage) };
            self.emit(target, None, RuntimeEventBody::TurnAborted(payload));
            // The Stop ended a turn, not the session: OpenCode's lives on, and so may a run the abort never reached. `turn.aborted` alone reads
            // `stopped`, a session the roster reads as dead (every running row `interrupted`, a child relaunched on the server's word included) and the
            // host refuses a later Stop on, so it goes back to `ready`, as Claude's and Grok's do after every settled turn.
            self.emit(target, None, session_ready("turn:interrupted"));
        }
    }

    /// `POST /session/<nonexistent>/abort` answers `200 true`: it proves nothing. `session_id`: the thread's own by default.
    async fn abort_session(&self, timeout_ms: i64, session_id: Option<&str>) -> Result<()> {
        let session_id = session_id.map_or_else(|| self.session_id(), str::to_owned);
        forgotten_is_ok(self.client.post::<Value>(&open_code_routes::abort(&session_id), OpenCodeRequestOptions::new(timeout_ms)).await)
    }

    /// Abort every descendant of `root_id`, the thread's own session by default. Never fails.
    async fn abort_descendants(&self, root_id: Option<&str>) {
        let root_id = root_id.map_or_else(|| self.session_id(), str::to_owned);
        let visited = Rc::new(RefCell::new(HashSet::from([root_id.clone()])));
        let visit = abort_children(self.client.clone(), visited, root_id, false);
        // The whole fleet interrupt is bounded, however many children there are: the runaway-fleet case is precisely when Stop has to work (§3.1).
        let _ = with_deadline(
            async move {
                visit.await;
                Ok(())
            },
            DeadlineOptions::new("opencode descendant abort", AGENT_HOST_DEADLINES.interrupt_all_ms),
        )
        .await;
    }

    /// §3.1: before `session.exited` the adapter settles the in-flight turn, closes every request parked on this transport, and only then reports the
    /// exit. A running state never outlives its process. Idempotent: every call shares the first's promise, and its reason. Never fails.
    pub fn stop(self: &Rc<Self>, input: OpenCodeStopInput) -> Promise<()> {
        let closing = self.closing.borrow().clone();
        closing.unwrap_or_else(|| {
            let closing = rt::spawn(self.clone().do_stop(input));
            self.closing.replace(Some(closing.clone()));
            closing
        })
    }

    async fn do_stop(self: Rc<Self>, input: OpenCodeStopInput) {
        if self.closed.replace(true) {
            return;
        }
        self.state.borrow_mut().stopped = true;
        self.closed_deferred.resolve(());
        self.cancel_idle_reconciliation();

        self.settle_pending_requests().await;
        self.close_child_agents(&input.reason, CloseChildAgentsScope::All);

        let turn = {
            let mut state = self.state.borrow_mut();
            let turn_id = state.active_turn_id.clone();
            turn_id.map(|turn_id| {
                let token_usage = take_turn_token_usage(&mut state, false);
                state.active_turn_id = None;
                (turn_id, token_usage)
            })
        };
        if let Some((turn_id, token_usage)) = turn {
            let state = if input.host_initiated { RuntimeTurnState::Interrupted } else { RuntimeTurnState::Failed };
            self.emit(
                Some(&turn_id),
                None,
                RuntimeEventBody::TurnCompleted(TurnCompletedPayload {
                    error_message: Some(input.reason.clone()),
                    token_usage: Some(token_usage),
                    ..TurnCompletedPayload::new(state)
                }),
            );
        }

        if input.host_initiated && !self.server.has_exited() {
            // Abort the parent FIRST so it cannot spawn a new child while the adapter reads the tree (§4.5 teardown ordering).
            let _ = self.abort_session(1_000, None).await;
            self.abort_descendants(None).await;
        }

        self.pump_abort.abort();
        if let Some(session_tools) = &self.session_tools {
            // Revoked at once: the endpoint refuses it from here on. The disconnect is awaited (bounded, never failing): the thread's next start
            // re-registers the same name, and must come after it.
            session_tools.revoke();
            if !self.server.has_exited() {
                disconnect_open_code_session_tools(&self.client, &session_tools.server_name).await;
            }
        }
        self.update_record(|record| {
            record.status = if input.host_initiated { ProviderSessionStatus::Stopped } else { ProviderSessionStatus::Error };
            if !input.host_initiated {
                record.last_error = Some(input.reason.clone());
            }
            record.active_turn_id = None;
        });
        // A fresh session can always be opened from the persisted cursor.
        let exit_kind = if input.host_initiated { RuntimeSessionExitKind::Graceful } else { RuntimeSessionExitKind::Error };
        let payload = SessionExitedPayload { reason: Some(input.reason), ..SessionExitedPayload::new(true, exit_kind) };
        self.emit(None, None, RuntimeEventBody::SessionExited(payload));
        self.server.release();
        let thread_id = self.state.borrow().thread_id.clone();
        (self.deps.on_closed)(&thread_id);
    }

    // --- compaction, reads and rollback ---

    /// Native compaction, answered once its run has ended. The server does **not** refuse `summarize` during an active turn (fixtures README
    /// observation 16), it compacts anyway, so the refusal is a **client-side invariant with no server backstop**, enforced here: a user could
    /// otherwise compact the context out from under a running turn.
    pub fn compact(self: &Rc<Self>) -> Promise<Result<()>> {
        let this = self.clone();
        rt::spawn(async move {
            let model = parse_open_code_model_slug(&this.last_model_slug.borrow());
            let model = model.ok_or_else(|| Error::new("OpenCode compaction requires an active 'provider/model' selection."))?;
            let session = this.clone();
            let work = move || async move {
                if session.closed.get() {
                    return Err(Error::new("OpenCode session is closed."));
                }
                if session.state.borrow().active_turn_id.is_some() {
                    return Err(Error::new("OpenCode cannot compact while a turn is running."));
                }
                // The summary this writes is the host's own, no reply: it opens no turn (`claim_reply`). `summarize` answers once the compaction's run
                // ended, so the flag covers every frame of it that can open one.
                session.state.borrow_mut().host_compacting = true;
                let body = SummarizeBody { provider_id: model.provider_id, model_id: model.model_id, auto: false };
                let options = OpenCodeRequestOptions::new(COMPACTION_TIMEOUT_MS).body(&body);
                let answered = session.client.post::<Value>(&open_code_routes::summarize(&session.session_id()), options).await;
                session.state.borrow_mut().host_compacting = false;
                answered.map(|_| ())
            };
            this.prompt_lock.run(work).await
        })
    }

    /// The conversation as OpenCode's store has it.
    pub fn read_thread(self: &Rc<Self>) -> Promise<Result<ThreadSnapshot>> {
        let this = self.clone();
        rt::spawn(async move { this.read_snapshot().await })
    }

    async fn read_snapshot(&self) -> Result<ThreadSnapshot> {
        let (thread_id, session_id) = {
            let state = self.state.borrow();
            (state.thread_id.clone(), state.open_code_session_id.clone())
        };
        Ok(to_thread_snapshot(thread_id, &self.list_messages(&session_id).await?))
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
        let this = self.clone();
        let work = move || async move { this.fork_before(num_turns, target).await };
        rt::spawn(self.prompt_lock.run(work))
    }

    async fn fork_before(&self, num_turns: i64, target: Option<RollbackTarget>) -> Result<ThreadSnapshot> {
        let boundary_id = match &target {
            Some(target) => {
                self.forked_message_ids.borrow().get(&target.first_removed_turn_id).unwrap_or(&target.first_removed_turn_id).clone()
            }
            None => {
                let snapshot = self.read_snapshot().await?;
                let target_index = (snapshot.turns.len() as i64).saturating_sub(num_turns).max(0);
                match snapshot.turns.get(target_index as usize) {
                    Some(turn) => turn.id.clone(),
                    None => return Ok(snapshot),
                }
            }
        };
        let source_id = self.session_id();
        let list = self.list_messages(&source_id).await?;
        let Some(target_message_index) = list.iter().position(|entry| entry.id() == Some(&boundary_id)) else {
            return Err(Error::new(if target.is_some() {
                "opencode: the turn to rewind to is no longer in this session"
            } else {
                "The OpenCode rewind boundary is no longer available."
            }));
        };
        // The user message that opens the boundary turn, and so how many messages the fork keeps.
        let opening = list[..=target_message_index].iter().rposition(|entry| entry.role() == Some(OpenCodeMessageRole::User));
        let expected_count = opening.unwrap_or(target_message_index);

        let bounded = || OpenCodeRequestOptions::new(AGENT_HOST_DEADLINES.session_open_ms);
        let body = ForkBody {
            message_id: list[expected_count].id().map(str::to_owned),
            directory: Some(self.state.borrow().directory.clone()),
        };
        let fork = self.client.post::<Value>(&open_code_routes::fork(&source_id), bounded().body(&body)).await?;
        let fork_id = get_str(&fork, &["id"]).ok_or_else(|| Error::new("OpenCode session fork returned no session payload."))?;
        // A fork the rewind cannot use is deleted, never left in OpenCode's session list as an orphan no thread owns (as `fork.rs` does).
        let forked = match self.verify_fork(fork_id, expected_count).await {
            Ok(forked) => forked,
            Err(error) => {
                let _ = self.client.delete::<Value>(&open_code_routes::session(fork_id), bounded()).await;
                return Err(error);
            }
        };

        self.remember_fork(&list, &forked, target.as_ref().map(|target| target.retained_turn_ids.as_slice()));
        self.settle_pending_requests().await;
        // The fork leaves the source session's children behind, and their work with the abandoned branch: closed on our books first (every open call,
        // then every live run) while their frames are still ours to read; then aborted on the server, the source session first so it cannot start
        // another while the tree is read (as a stop does), once the re-point has made every frame of theirs, the aborts' own included, a foreign
        // session's.
        let dropped: IndexSet<String> = target.into_iter().flat_map(|target| target.dropped_turn_ids).collect();
        let (abandoned, events) = {
            let mut state = self.state.borrow_mut();
            let abandoned = (!state.child_agents.is_empty()).then(|| state.open_code_session_id.clone());
            (abandoned, close_child_work_left_behind(&mut state, &self.normalize_context(), REWIND_LEFT_BEHIND_REASON, &dropped))
        };
        self.emit_all(events);
        {
            let mut state = self.state.borrow_mut();
            repoint_session(&mut state, fork_id);
            // Every prompt the fork holds is the past, re-minted: a copied reply whose frame reaches the stream after this (one its run never completed,
            // say) is no reply beginning, and opens no turn.
            for prompt_id in forked.iter().filter(|entry| entry.role() == Some(OpenCodeMessageRole::User)).filter_map(OpenCodeMessageWithParts::id) {
                claim_prompt(&mut state, prompt_id);
            }
        }
        if let Some(abandoned) = abandoned {
            let _ = self.abort_session(1_000, Some(&abandoned)).await;
            self.abort_descendants(Some(&abandoned)).await;
        }
        self.update_record(|record| {
            record.status = ProviderSessionStatus::Ready;
            record.active_turn_id = None;
        });
        self.emit(None, None, RuntimeEventBody::ThreadStarted(ThreadStartedPayload { provider_thread_id: fork_id.to_owned() }));
        let thread_id = self.state.borrow().thread_id.clone();
        let answers = forked.iter().filter(|entry| entry.role() == Some(OpenCodeMessageRole::Assistant));
        Ok(ThreadSnapshot { thread_id, turns: answers.map(|entry| snapshot_turn(entry, vec![])).collect() })
    }

    /// The fork's messages, once they are exactly the ones asked for and the fork has the ruleset.
    async fn verify_fork(&self, fork_id: &str, expected_count: usize) -> Result<Vec<OpenCodeMessageWithParts>> {
        let forked = self.list_messages(fork_id).await?;
        if forked.len() != expected_count {
            return Err(Error::new("OpenCode did not preserve the requested rewind boundary."));
        }
        let denied_rules = self.denied_rules.borrow().clone();
        let body = UpdateSessionBody { permission: self.ruleset(&denied_rules) };
        let options = OpenCodeRequestOptions::new(AGENT_HOST_DEADLINES.session_open_ms).body(&body);
        self.client.patch::<Value>(&open_code_routes::session(fork_id), options).await?;
        Ok(forked)
    }

    async fn list_messages(&self, session_id: &str) -> Result<Vec<OpenCodeMessageWithParts>> {
        let options = OpenCodeRequestOptions::new(AGENT_HOST_DEADLINES.session_open_ms);
        Ok(match self.client.get::<Value>(&open_code_routes::messages(session_id), options).await? {
            Value::Array(messages) => messages.into_iter().map(OpenCodeMessageWithParts::from).collect(),
            _ => vec![],
        })
    }

    /// Carry `forked_message_ids` across a rollback fork. The fork holds `source`'s messages before the boundary, in order, under fresh ids (fixtures
    /// README observation 17), so the mapping is positional, and taken only when every position's role agrees, or nothing carries over and a rewind to
    /// a turn this one kept refuses. A message the fork cut drops out, and so does the pre-fork spelling of one the map already names by its original
    /// id.
    fn remember_fork(&self, source: &[OpenCodeMessageWithParts], fork: &[OpenCodeMessageWithParts], retained_turn_ids: Option<&[String]>) {
        let pairs: Option<IndexMap<String, String>> = fork
            .iter()
            .enumerate()
            .map(|(index, entry)| {
                let from = source.get(index)?;
                let same_role = entry.info.get("role") == from.info.get("role");
                Some((from.id()?.to_owned(), entry.id()?.to_owned())).filter(|_| same_role)
            })
            .collect();
        let mut moved = pairs.unwrap_or_default();
        let mut carried: IndexMap<String, String> = IndexMap::new();
        for (named, current) in self.forked_message_ids.borrow().iter() {
            if let Some(next) = moved.shift_remove(current) {
                carried.insert(named.clone(), next);
            }
        }
        carried.extend(moved);
        // Keep only ids the host can name, avoiding every intermediate tool message in the persisted cursor. Legacy count-only callers lack this list.
        if let Some(retained) = retained_turn_ids {
            let retained: HashSet<&String> = retained.iter().collect();
            carried.retain(|id, _| retained.contains(id));
        }
        self.forked_message_ids.replace(carried);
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

// --- Free helpers ---

fn warning(message: &str, detail: Value) -> RuntimeEventBody {
    RuntimeEventBody::RuntimeWarning(RuntimeWarningPayload { message: message.to_owned(), detail: Some(detail), ..RuntimeWarningPayload::default() })
}

fn session_ready(reason: &str) -> RuntimeEventBody {
    let payload = SessionStateChangedPayload { reason: Some(reason.to_owned()), ..SessionStateChangedPayload::new(RuntimeSessionState::Ready) };
    RuntimeEventBody::SessionStateChanged(payload)
}

/// No turn runs any more.
fn close_turn(state: &mut OpenCodeSessionState) {
    state.active_turn_id = None;
    state.active_agent = None;
    state.active_variant = None;
}

/// `turn_id` has settled, and it is not the turn a Stop interrupted: that turn's run ended before this one's began, so the Stop's leftovers are over
/// and nothing of it may keep dropping the parent's output (`suppress_interrupted_output` in `normalize.rs`), a background answer that wakes the parent
/// later included, whose reply would otherwise never be written. Every path a turn settles by calls it: only `complete_turn` used to clear these, so a
/// later turn that failed (a rate limit, say) left the Stop's id behind for good. The interrupted turn's own settle keeps them, as does a submit the
/// server refused (`rollback_admission`): no run began.
fn end_interruption_before(state: &mut OpenCodeSessionState, turn_id: &str) {
    if state.interrupted_turn_id.as_deref() != Some(turn_id) {
        end_interruption(state);
    }
}

/// A 404 is success: what was to be answered or ended is gone.
fn forgotten_is_ok(answered: Result<Value>) -> Result<()> {
    match answered {
        Err(error) if !is_open_code_not_found(&error) => Err(error),
        _ => Ok(()),
    }
}

async fn resolve_denials(client: &OpenCodeClient, denied_servers: &[String], ctx: &AdapterContext) -> Vec<String> {
    let warn = |message: &str, detail: Option<&Value>| ctx.logger.warn(message, detail.map(|detail| detail.clone().into()));
    resolve_open_code_denials(client, denied_servers, Some(&warn)).await
}

fn permission_ruleset(
    runtime_mode: RuntimeMode,
    isolate: bool,
    session_tools: Option<&OpenCodeSessionToolsLaunch>,
    deny: &[String],
) -> OpenCodePermissionRuleset {
    let own = session_tools.map(|session_tools| session_tools.server_name.as_str());
    with_session_tool_rules(build_open_code_permission_rules(runtime_mode), SessionToolIsolation { isolate, own, deny })
}

/// Abort `session_id` (when `abort_it`), then every session below it not `visited` yet, 8 at a time. Each step is bounded; none fails.
fn abort_children(client: OpenCodeClient, visited: Rc<RefCell<HashSet<String>>>, session_id: String, abort_it: bool) -> LocalBoxFuture<'static, ()> {
    Box::pin(async move {
        let bounded = || OpenCodeRequestOptions::new(AGENT_HOST_DEADLINES.interrupt_child_ms);
        if abort_it {
            let aborted = client.post::<Value>(&open_code_routes::abort(&session_id), bounded());
            let deadline = DeadlineOptions::new("opencode child abort", AGENT_HOST_DEADLINES.interrupt_child_ms);
            let _ = with_deadline(aborted, deadline).await;
        }
        let children = client.get::<Value>(&open_code_routes::children(&session_id), bounded()).await;
        let Ok(Value::Array(children)) = children else { return };
        let next: Vec<String> = {
            let mut visited = visited.borrow_mut();
            children.iter().filter_map(|child| get_str(child, &["id"])).filter(|id| visited.insert((*id).to_owned())).map(str::to_owned).collect()
        };
        for_each_limited(next, 8, |child_id| async {
            abort_children(client.clone(), visited.clone(), child_id, true).await;
            Ok(())
        })
        .await;
    })
}

/// Whether `session_id` runs, by `GET /session/status`: an idle session is simply absent from the map (fixtures README observation 7); `busy` and
/// `retry` run.
fn runs_in(statuses: &Map<String, Value>, session_id: &str) -> bool {
    statuses.get(session_id).is_some_and(|status| get_str(status, &["type"]) != Some("idle"))
}

fn add_related(state: &mut OpenCodeSessionState, session_id: &str) {
    state.related_session_ids.insert(session_id.to_owned());
    if let (Some(_), Some(usage)) = (&state.active_turn_id, &mut state.turn_token_usage) {
        usage.has_subagents = true;
    }
}

/// `entry` as a turn: `items`, then its own info and parts.
fn snapshot_turn(entry: &OpenCodeMessageWithParts, mut items: Vec<Value>) -> ProviderThreadTurnSnapshot {
    push_message(&mut items, entry);
    ProviderThreadTurnSnapshot { id: entry.id().unwrap_or_default().to_owned(), items }
}

fn push_message(items: &mut Vec<Value>, entry: &OpenCodeMessageWithParts) {
    items.push(entry.info.clone());
    items.extend(entry.parts.iter().cloned());
}

/// `GET /session/:id/message` → the §4.1 snapshot.
///
/// A **turn is keyed on the assistant message**, because that is the unit `rollback_thread`'s count path counts: `num_turns` means exchanges, and
/// keying on every message would make `rollback(2)` remove one exchange instead of two. (An exchange that ran tools still spans several assistant
/// messages, which is why a rewind by turn ID never counts.) A replayed turn's id, this key, is what the fold keeps, so it is also what a rewind names.
///
/// Each turn's `items` additionally carry the **user message that prompted it**: `parentID` links them, and OpenCode can answer one prompt with several
/// assistant messages, so the prompt is attached to the first of them only. A prompt no assistant message names becomes a turn of its own, where it
/// stands: the trailing one not answered yet, and one the user overtook (a second prompt sent before the first was answered, or a compaction), which
/// OpenCode never answers. Either way replaying the history would otherwise silently lose something the user said.
///
/// `items` is opaque by contract; `history.rs` is the only reader that knows this shape.
fn to_thread_snapshot(thread_id: String, messages: &[OpenCodeMessageWithParts]) -> ThreadSnapshot {
    let by_id: IndexMap<&str, &OpenCodeMessageWithParts> = messages.iter().filter_map(|entry| Some((entry.id()?, entry))).collect();
    let of_role = |entry: &OpenCodeMessageWithParts, role| entry.role() == Some(role);
    let answered: HashSet<&str> =
        messages.iter().filter(|entry| of_role(entry, OpenCodeMessageRole::Assistant)).filter_map(OpenCodeMessageWithParts::parent_id).collect();
    let mut claimed: HashSet<&str> = HashSet::new();
    let mut turns = vec![];
    for entry in messages {
        match entry.role() {
            Some(OpenCodeMessageRole::User) if entry.id().is_none_or(|id| !answered.contains(id)) => turns.push(snapshot_turn(entry, vec![])),
            Some(OpenCodeMessageRole::Assistant) => {
                let mut items = vec![];
                // Only the FIRST assistant message of a prompt carries it, so a multi-message answer does not replay the user's text twice.
                if let Some(parent_id) = entry.parent_id()
                    && let Some(prompt) = by_id.get(parent_id)
                    && claimed.insert(parent_id)
                {
                    push_message(&mut items, prompt);
                }
                turns.push(snapshot_turn(entry, items));
            }
            _ => {}
        }
    }
    ThreadSnapshot { thread_id, turns }
}

/// Two directory spellings name the same location. Raw equality misreads a trailing slash as a cwd change and needlessly forks the session on every
/// resume. A session that names none is taken to be in place.
fn same_directory(left: Option<&str>, right: &str) -> bool {
    match left {
        None | Some("") => true,
        Some(left) => left.trim_end_matches('/') == right.trim_end_matches('/'),
    }
}

/// Answers are keyed by `question-<index>-<header-slug>`, then by header/text.
fn to_question_answers(request: Option<&OpenCodeQuestionRequest>, answers: &Map<String, Value>) -> Vec<Vec<String>> {
    let Some(request) = request else {
        return rt::json::keys(answers).into_iter().map(|key| to_answer_list(answers.get(key))).collect();
    };
    let answer = |key: &str| answers.get(key).filter(|value| !value.is_null());
    let of_question = |(index, question): (usize, &OpenCodeQuestion)| {
        let header = str16::trim(&question.header).to_lowercase();
        let slug = format!("question-{index}-{}", re!(r"[^a-z0-9_-]+", "g").replace(&header, "-"));
        let raw = answer(&slug).or_else(|| answer(&format!("question-{index}"))).or_else(|| answer(&question.header)).or_else(|| answer(&question.question));
        to_answer_list(raw)
    };
    request.questions.iter().enumerate().map(of_question).collect()
}

fn to_answer_list(value: Option<&Value>) -> Vec<String> {
    match value {
        Some(Value::Array(entries)) => entries.iter().filter_map(Value::as_str).map(str::to_owned).collect(),
        Some(Value::String(answer)) if !str16::trim(answer).is_empty() => vec![answer.clone()],
        _ => vec![],
    }
}

fn describe_reason(kind: &str) -> &'static str {
    match kind {
        "exit" => "exited",
        "signal" => "was killed",
        _ => "failed",
    }
}
