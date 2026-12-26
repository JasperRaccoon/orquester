//! Port of apps/daemon/src/agent-host/adapters/antigravity/session.ts
//!
//! Antigravity adapter: one `agy acp` child per thread.
//!
//! **Shared state.** The session is an `Rc<AntigravitySession>`; each piece of its state is its own `Cell` or `RefCell`, copied out before any
//! callback, event or `.await`. A call that answers a [`Promise`] has done everything up to its first wait when it returns, and runs to its end
//! whether or not the promise is awaited.
use super::config::AntigravityConfig;
use super::events::AntigravityEvents;
use indexmap::IndexMap;
use orq_adapter_grok_1::agent_host::adapters::grok::acp::errors::{AcpRpcError, AcpTransportClosedError};
use orq_adapter_grok_1::agent_host::adapters::grok::acp::generated::schema::{
    AgentCapabilities, InitializeResponse, PromptCapabilities, RequestPermissionOutcome, RequestPermissionResponse,
};
use orq_adapter_grok_1::agent_host::adapters::grok::acp::peer::{AcpPeer, AcpRequestOptions};
use orq_adapter_grok_3::agent_host::adapters::grok::acp::connection::{AcpClientInfo, AcpConnection, AcpConnectionOptions, AcpHandshakeInput};
use orq_adapters_1::agent_host::adapters::attachment_lines::{AttachmentPathLine, append_attachment_path_lines};
use orq_agent_host_boxes_1::agent_host::adapter::{AdapterContext, BuildEnvInput, SendTurnInput, SendTurnResult, StartSessionInput};
use orq_agent_host_session_tools_2::agent_host::session_tools::{
    SessionToolsGrant, SessionToolsLaunch, issue_session_tools_grant, launch_home_key,
};
use orq_agent_host_store_1::agent_host::orchestration::version_gate::check_minimum_version;
use orq_agent_host_support_2::agent_host::support::deadline::{AGENT_HOST_DEADLINES, DeadlineOptions, with_deadline};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    ANTIGRAVITY_ACP_ARGS, ANTIGRAVITY_LOGIN, AgentAdapterId, AuthStatusPayload, InteractionMode, ModelSelection, ProviderSession,
    ProviderSessionStatus, RuntimeEvent, RuntimeEventBody, RuntimeMode, RuntimeSessionExitKind, RuntimeSessionState, RuntimeTurnState,
    SESSION_TOOLS_SERVER_NAME, SessionExitedPayload, SessionStartedPayload, SessionStateChangedPayload, ThreadStartedPayload,
    TurnCompletedPayload, TurnStartedPayload,
};
use rt::{Deferred, Error, Promise, Result, base64, fs, json, promise, str16, url};
use serde_json::{Value, json};
use std::cell::{Cell, OnceCell, RefCell};
use std::rc::Rc;
use std::sync::LazyLock;

/// What a missing or expired Google login is told as.
pub static SIGN_IN: LazyLock<String> = LazyLock::new(|| format!("Sign in to Antigravity on this host with {ANTIGRAVITY_LOGIN}"));

/// `clientInfo`: how the adapter names itself to the CLI.
pub static CLIENT_INFO: LazyLock<AcpClientInfo> =
    LazyLock::new(|| AcpClientInfo { name: "orquester".to_owned(), version: "0.0.0".to_owned() });

/// What a failure is told as. OAuth flows and RPC error data may contain private details. Never relay them to clients or logs.
pub fn failure_message(error: &Error) -> String {
    if let Some(error) = error.downcast_ref::<AcpRpcError>() {
        if error.code == -32000 {
            return SIGN_IN.clone();
        }
        if error.code == -32002 {
            return "Antigravity could not find this conversation in the current CLI profile.".to_owned();
        }
        if error.code == -32003 || rt::re!(r"RESOURCE_EXHAUSTED|rate.limit|quota", "i").test(&error.wire_message) {
            return "Antigravity's usage limit was reached. Check the plan and quota in the official CLI.".to_owned();
        }
        return format!("Antigravity rejected {} (ACP {}).", error.method, error.code);
    }
    if error.is::<AcpTransportClosedError>() {
        return "The Antigravity CLI connection closed.".to_owned();
    }
    error.message().to_owned()
}

/// [`initialize`]'s answer.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct AntigravityInit {
    pub version: String,
    pub capabilities: AgentCapabilities,
}

/// The ACP handshake, without a sign-in. `Err` for a server that is not Google's, or one older than this build supports.
pub async fn initialize(connection: &AcpConnection) -> Result<AntigravityInit> {
    // Google reuses the CLI's login. Never select an interactive OAuth method on a background pipe.
    let init = match connection.handshake(AcpHandshakeInput { skip_authenticate: true, ..Default::default() }).await {
        // An answer that is no object at all.
        Err(error) if error.name() == "TypeError" => InitializeResponse::default(),
        init => init?,
    };
    let info = init.agent_info.flatten().filter(|info| init.protocol_version == 1 && info.name == "Antigravity ACP Server");
    let Some(info) = info else {
        return Err(Error::new("Expected Google's Antigravity ACP v1 server. Check the agy installation."));
    };
    let gate = check_minimum_version(AgentAdapterId::Antigravity, Some(&info.version));
    if !gate.ok {
        return Err(Error::new(gate.message.unwrap_or_default()));
    }
    Ok(AntigravityInit { version: info.version, capabilities: init.agent_capabilities.unwrap_or_default() })
}

/// `session/new`'s and `session/resume`'s common params.
fn session_params(cwd: &str, capabilities: &AgentCapabilities, grant: Option<&SessionToolsGrant>) -> Value {
    let mcp_servers: Vec<Value> = grant
        .iter()
        .map(|grant| {
            json!({
                "type": "http", "name": SESSION_TOOLS_SERVER_NAME, "url": grant.url,
                "headers": [{ "name": "Authorization", "value": grant.authorization }],
            })
        })
        .collect();
    let mut params = json!({ "cwd": cwd, "mcpServers": mcp_servers });
    let appends = capabilities.meta.as_ref().and_then(|meta| json::get_bool(meta, &["antigravity", "systemPrompt", "append"])) == Some(true);
    if let Some(append) = grant.map(|grant| &grant.prepared.instructions).filter(|append| appends && !append.is_empty()) {
        params["_meta"] = json!({ "antigravity": { "systemPrompt": { "append": append } } });
    }
    params
}

const MIB: i64 = 1024 * 1024;

/// The prompt's content blocks: the text first, with a path line for every attachment the CLI does not take inline.
async fn prompt_blocks(context: &AdapterContext, input: &SendTurnInput, caps: &PromptCapabilities) -> Result<Vec<Value>> {
    let mut paths = Vec::new();
    let mut blocks = Vec::new();
    let mut remaining = 50 * MIB;
    for attachment in &input.attachments {
        let path = context.resolve_attachment_path(&input.thread_id, attachment.id()).await?;
        let size = attachment.size_bytes();
        let within = |limit: i64| size.is_some_and(|size| size <= limit);
        let mime = json::non_empty(attachment.mime_type());
        let image = caps.image == Some(true)
            && attachment.attachment_type() == "image"
            && mime.is_some_and(|mime| rt::re!(r"^image\/(bmp|jpeg|png|webp)$").test(mime));
        let audio = caps.audio == Some(true)
            && mime.is_some_and(|mime| rt::re!(r"^audio\/(aac|flac|mp3|mpeg|mp4|m4a|ogg|wav|webm|x-m4a)$").test(mime))
            && within(20 * MIB);
        let text = mime.is_some_and(|mime| mime.starts_with("text/")) && within(MIB);
        if within(remaining) && (image || audio) {
            let data = base64::encode(fs::read_file(&path).await?);
            blocks.push(json!({ "type": if image { "image" } else { "audio" }, "mimeType": mime, "data": data }));
        } else if within(remaining) && caps.embedded_context == Some(true) && (text || mime == Some("application/pdf")) {
            let mut resource = json!({ "uri": url::path_to_file_url(&path).href(), "mimeType": mime });
            if text {
                resource["text"] = fs::read_file_to_string(&path).await?.into();
            } else {
                resource["blob"] = base64::encode(fs::read_file(&path).await?).into();
            }
            blocks.push(json!({ "type": "resource", "resource": resource }));
        } else {
            paths.push(AttachmentPathLine { name: attachment.name().to_owned(), path });
            continue;
        }
        remaining -= size.unwrap_or_default();
    }
    let text = append_attachment_path_lines(&input.input, &paths, None);
    if !text.is_empty() {
        blocks.insert(0, json!({ "type": "text", "text": text }));
    }
    Ok(blocks)
}

/// The conversation of a cursor of ours.
fn cursor_id(cursor: Option<&Value>) -> Option<&str> {
    let cursor = cursor?;
    if json::get_num(cursor, &["schemaVersion"]) != Some(1.0) {
        return None;
    }
    json::get_str(cursor, &["sessionId"]).filter(|id| !str16::trim(id).is_empty())
}

/// Resolves once the permission answers settled just before are on the wire: the peer writes one the round after it settled. Await it in a
/// future spawned after they were.
pub(super) async fn permission_answers_written() {
    promise::after_microtasks(2).await;
}

/// Why the open turn will end `failed`: the first failure of its prompts.
#[derive(Clone, Debug, PartialEq, Eq)]
struct TurnFailure {
    /// The prompt's `stopReason` as it came: absent is `None`, a `null` `Some(None)`.
    reason: Option<Option<String>>,
    message: String,
}

/// One thread's live CLI and conversation.
pub struct AntigravitySession {
    pub events: Rc<AntigravityEvents>,
    pub config: AntigravityConfig,
    context: AdapterContext,
    input: StartSessionInput,
    /// Set by [`Self::new`] right after the spawn, whose callbacks need the session.
    connection: OnceCell<Rc<AcpConnection>>,
    created_at: String,
    /// The provider's conversation; "" until it opened.
    session_id: RefCell<String>,
    grant: RefCell<Option<SessionToolsGrant>>,
    capabilities: RefCell<AgentCapabilities>,
    selection: RefCell<ModelSelection>,
    /// The outstanding `session/prompt` calls, by `prompt_seq`: each settles once its answer was handled.
    prompts: RefCell<IndexMap<u64, Promise<()>>>,
    prompt_seq: Cell<u64>,
    interrupted: Cell<bool>,
    full_access: Cell<bool>,
    failure: RefCell<Option<TurnFailure>>,
    ready: Cell<bool>,
    /// The one stop, once started.
    stopping: RefCell<Option<Promise<()>>>,
}

impl AntigravitySession {
    /// Spawn `command` for the thread; [`Self::open`] does the handshake. `on_exit` is called once, with this session, when the CLI is gone and
    /// its rows were pushed: the adapter compares it (`Rc::ptr_eq`) with the thread's current one. `Err` when the environment cannot be built
    /// or `spawn` throws.
    pub fn new(
        context: AdapterContext,
        input: StartSessionInput,
        command: &str,
        push: Rc<dyn Fn(RuntimeEvent)>,
        on_exit: Rc<dyn Fn(&Rc<AntigravitySession>)>,
    ) -> Result<Rc<Self>> {
        let auto_compact_at = input.auto_compact_limits.as_ref().and_then(|limits| limits.get(&input.model_selection.model)).copied();
        let session = Rc::new(Self {
            created_at: context.clock.now_iso(),
            selection: RefCell::new(input.model_selection.clone()),
            events: Rc::new(AntigravityEvents::new(context.clone(), input.thread_id.clone(), push, auto_compact_at)),
            config: AntigravityConfig::new(),
            connection: OnceCell::new(),
            session_id: RefCell::default(),
            grant: RefCell::default(),
            capabilities: RefCell::default(),
            prompts: RefCell::default(),
            prompt_seq: Cell::default(),
            interrupted: Cell::default(),
            full_access: Cell::default(),
            failure: RefCell::default(),
            ready: Cell::default(),
            stopping: RefCell::default(),
            context,
            input,
        });
        let mut env = session.context.build_env(BuildEnvInput {
            thread_id: session.input.thread_id.clone(),
            home: session.input.home.clone(),
            project_path: None,
            extra_env: None,
        })?;
        // Tokens, for the whole process: the selected model's limit (Settings → Agent chat).
        if let Some(at) = auto_compact_at {
            env.insert("AGY_CLI_AUTO_COMPACT_OVERRIDE".to_owned(), at.to_string());
        }
        let args = ANTIGRAVITY_ACP_ARGS.map(str::to_owned).to_vec();
        let (events, exited) = (session.events.clone(), session.clone());
        let connection = AcpConnection::spawn(AcpConnectionOptions {
            // Do not log ACP frames. Session setup carries the ephemeral in-chat MCP authorization.
            on_warning: Some(Rc::new(move |message, _| events.warn(message))),
            on_exit: Some(Box::new(move |_, _| {
                exited.handle_exit();
                on_exit(&exited);
            })),
            ..AcpConnectionOptions::new(command, args, env, session.input.cwd.clone(), CLIENT_INFO.clone())
        })?;
        let weak = Rc::downgrade(&session);
        connection.peer.on_request("session/request_permission", move |params, _| {
            let session = weak.upgrade().filter(|session| !session.interrupted.get() && !session.is_stopping());
            let answer = session.map_or_else(
                || Promise::resolved(RequestPermissionResponse { outcome: RequestPermissionOutcome::Cancelled, ..Default::default() }),
                |session| {
                    let session_id = session.session_id.borrow().clone();
                    session.events.ask(&params, &session_id, session.full_access.get())
                },
            );
            async move { Ok(Some(json::to_value(&answer.await))) }
        });
        let weak = Rc::downgrade(&session);
        connection.peer.on_notification("session/update", move |params| {
            let Some(session) = weak.upgrade() else { return Ok(()) };
            let update = params.get("update").filter(|update| json::truthy(update));
            let foreign = {
                let session_id = session.session_id.borrow();
                !session_id.is_empty() && json::get_str(&params, &["sessionId"]) != Some(session_id.as_str())
            };
            let Some(update) = update.filter(|_| !foreign) else {
                session.events.warn("Invalid Antigravity session update.");
                return Ok(());
            };
            if session.config.update(Some(update))? {
                return Ok(());
            }
            if session.ready.get() { session.events.update(update) } else { Ok(()) }
        });
        let _ = session.connection.set(connection);
        Ok(session)
    }

    /// The CLI is gone.
    fn handle_exit(&self) {
        self.revoke_grant();
        if self.ready.get() {
            self.events.finish(if self.interrupted.get() {
                TurnCompletedPayload::new(RuntimeTurnState::Interrupted)
            } else {
                TurnCompletedPayload {
                    error_message: Some("Antigravity exited during the turn.".to_owned()),
                    ..TurnCompletedPayload::new(RuntimeTurnState::Failed)
                }
            });
            if !self.is_stopping() {
                self.events.emit(RuntimeEventBody::SessionExited(SessionExitedPayload {
                    recoverable: true,
                    exit_kind: RuntimeSessionExitKind::Error,
                    reason: Some("The Antigravity CLI exited.".to_owned()),
                }));
            }
        }
        self.ready.set(false);
    }

    fn connection(&self) -> &Rc<AcpConnection> {
        self.connection.get().expect("`new` sets the connection before it answers the session")
    }

    fn peer(&self) -> &Rc<AcpPeer> {
        &self.connection().peer
    }

    fn is_stopping(&self) -> bool {
        self.stopping.borrow().is_some()
    }

    fn revoke_grant(&self) {
        let grant = self.grant.borrow().clone();
        if let Some(grant) = grant {
            grant.revoke();
        }
    }

    fn provider_session_id(&self) -> String {
        self.session_id.borrow().clone()
    }

    /// The session as the host lists it (TS `snapshot`).
    pub fn snapshot(&self) -> ProviderSession {
        let active_turn_id = self.events.turn_id();
        let session_id = self.session_id.borrow().clone();
        ProviderSession {
            thread_id: self.input.thread_id.clone(),
            runtime_mode: self.input.runtime_mode,
            cwd: Some(self.input.cwd.clone()),
            created_at: self.created_at.clone(),
            updated_at: self.context.clock.now_iso(),
            model: Some(self.config.model().unwrap_or_else(|| self.selection.borrow().model.clone())),
            status: if !self.ready.get() {
                ProviderSessionStatus::Starting
            } else if active_turn_id.is_some() {
                ProviderSessionStatus::Running
            } else {
                ProviderSessionStatus::Ready
            },
            active_turn_id,
            resume_cursor: (!session_id.is_empty()).then(|| json!({ "schemaVersion": 1, "sessionId": session_id })),
            last_error: None,
        }
    }

    /// Handshake, the session-tools grant, then `session/new`, or `session/resume` with a cursor of ours. The caller stops the session when
    /// this fails.
    pub fn open(self: &Rc<Self>) -> Promise<Result<ProviderSession>> {
        let session = self.clone();
        rt::spawn(async move { session.open_conversation().await })
    }

    async fn open_conversation(&self) -> Result<ProviderSession> {
        let AntigravityInit { capabilities, .. } = initialize(self.connection()).await?;
        self.capabilities.replace(capabilities.clone());
        let StartSessionInput { thread_id, cwd, home, project_path, resume_cursor, .. } = &self.input;
        let launch = SessionToolsLaunch {
            agent: AgentAdapterId::Antigravity,
            home: launch_home_key(home),
            project: project_path.clone().unwrap_or_else(|| cwd.clone()),
        };
        let tools = issue_session_tools_grant(&self.context, thread_id, &launch).await?;
        self.grant.replace(tools.grant.clone());
        if self.is_stopping() || self.connection().has_exited() {
            self.revoke_grant();
            return Err(Error::new("Antigravity stopped while opening."));
        }
        if tools.prepared.is_some_and(|prepared| !prepared.deny.is_empty()) {
            return Err(Error::new("Antigravity cannot enforce the requested MCP exclusions."));
        }
        let mut params = session_params(cwd, &capabilities, tools.grant.as_ref());
        let resume = cursor_id(resume_cursor.as_ref());
        if resume.is_some() && capabilities.session_capabilities.and_then(|session| session.resume.flatten()).is_none() {
            return Err(Error::new("Update Antigravity to resume this chat."));
        }
        if let Some(resume) = resume {
            params["sessionId"] = resume.into();
        }
        let method = if resume.is_some() { "session/resume" } else { "session/new" };
        let response = self.peer().request(method, Some(params), AcpRequestOptions::default()).await?;
        let answered = response.get("sessionId");
        let session_id = resume.or_else(|| answered.and_then(Value::as_str)).unwrap_or_default().to_owned();
        self.session_id.replace(session_id.clone());
        let mismatched = answered.is_some_and(|answered| json::truthy(answered) && answered.as_str() != Some(&session_id));
        if session_id.is_empty() || mismatched {
            return Err(Error::new("Invalid Antigravity session id."));
        }
        self.config.load(&response);
        if self.is_stopping() || self.connection().has_exited() {
            return Err(Error::new("Antigravity stopped while opening."));
        }
        self.ready.set(true);
        let resumed = resume.and(resume_cursor.clone());
        self.events.emit(RuntimeEventBody::SessionStarted(SessionStartedPayload { resume: resumed, message: None }));
        let state = SessionStateChangedPayload { state: RuntimeSessionState::Ready, reason: None, detail: None };
        self.events.emit(RuntimeEventBody::SessionStateChanged(state));
        self.events.emit(RuntimeEventBody::ThreadStarted(ThreadStartedPayload { provider_thread_id: session_id }));
        Ok(self.snapshot())
    }

    /// Prompt the CLI: a new turn, or a steer of the open one. Settles once the prompt is on its way, not when it is answered.
    pub fn send(self: &Rc<Self>, input: SendTurnInput) -> Promise<Result<SendTurnResult>> {
        let session = self.clone();
        rt::spawn(async move { session.prompt(input).await })
    }

    async fn prompt(self: &Rc<Self>, input: SendTurnInput) -> Result<SendTurnResult> {
        if !self.ready.get() || self.is_stopping() {
            return Err(Error::new("Antigravity is not running."));
        }
        let caps = self.capabilities.borrow().prompt_capabilities.clone().unwrap_or_default();
        let prompt = prompt_blocks(&self.context, &input, &caps).await?;
        let plan = input.interaction_mode == InteractionMode::Plan;
        let selection = input.model_selection.unwrap_or_else(|| self.selection.borrow().clone());
        if self.events.turn_id().is_none() {
            let runtime_mode = self.input.runtime_mode;
            self.config.apply(self.peer(), &self.provider_session_id(), &selection, runtime_mode, plan).await?;
            self.selection.replace(selection.clone());
            self.interrupted.set(false);
            self.full_access.set(runtime_mode == RuntimeMode::FullAccess && !plan);
            self.failure.replace(None);
            self.events.set_turn_id(Some(format!("agy-turn-{}", self.context.ids.uuid())));
            let model = self.config.model().unwrap_or(selection.model);
            self.events.emit(RuntimeEventBody::TurnStarted(TurnStartedPayload { model: Some(model), effort: None }));
        }
        let turn_id = self.events.turn_id().unwrap_or_default();
        // agy steers with another prompt. One logical turn can have multiple outstanding RPCs. The host watchdog owns turn liveness, including
        // time spent waiting on a user.
        let params = json!({ "sessionId": self.provider_session_id(), "prompt": prompt });
        let result = self.peer().request("session/prompt", Some(params), AcpRequestOptions::timeout(0));
        let seq = self.prompt_seq.get();
        self.prompt_seq.set(seq + 1);
        let done = Deferred::new();
        self.prompts.borrow_mut().insert(seq, done.promise());
        let (session, prompted) = (self.clone(), turn_id.clone());
        rt::spawn(async move {
            if result.is_settled() {
                // The caller gets the turn before it hears of its end.
                promise::after_microtasks(1).await;
            }
            match result.await {
                Ok(response) => session.settle(seq, &prompted, response.get("stopReason"), None),
                Err(error) => {
                    if error.downcast_ref::<AcpRpcError>().is_some_and(|error| error.code == -32000) {
                        session.events.emit(RuntimeEventBody::AuthStatus(AuthStatusPayload { error: Some(SIGN_IN.clone()), ..Default::default() }));
                    }
                    session.settle(seq, &prompted, Some(&"error".into()), Some(failure_message(&error)));
                }
            }
            done.resolve(());
        })
        .detach();
        Ok(SendTurnResult { turn_id, resume_cursor: self.snapshot().resume_cursor })
    }

    /// One prompt of `turn_id` ended with `reason`, its answer's `stopReason`. The last outstanding one ends the turn.
    fn settle(&self, seq: u64, turn_id: &str, reason: Option<&Value>, error_message: Option<String>) {
        self.prompts.borrow_mut().shift_remove(&seq);
        if self.events.turn_id().as_deref() != Some(turn_id) {
            return;
        }
        let stop_reason = reason.map(|reason| reason.as_str().map(str::to_owned));
        let cancelled = reason.and_then(Value::as_str) == Some("cancelled");
        if !cancelled && reason.and_then(Value::as_str) != Some("end_turn") {
            self.failure.borrow_mut().get_or_insert_with(|| TurnFailure {
                message: error_message
                    .unwrap_or_else(|| format!("Antigravity stopped ({}).", reason.map_or_else(|| "undefined".to_owned(), json::string))),
                reason: stop_reason.clone(),
            });
        }
        if !self.prompts.borrow().is_empty() {
            return;
        }
        let failure = self.failure.borrow().clone().filter(|_| !self.interrupted.get());
        self.events.finish(match failure {
            Some(TurnFailure { reason, message }) => TurnCompletedPayload {
                stop_reason: reason,
                error_message: Some(message),
                ..TurnCompletedPayload::new(RuntimeTurnState::Failed)
            },
            None => {
                let interrupted = self.interrupted.get() || cancelled;
                let state = if interrupted { RuntimeTurnState::Interrupted } else { RuntimeTurnState::Completed };
                TurnCompletedPayload { stop_reason, ..TurnCompletedPayload::new(state) }
            }
        });
    }

    /// Cancel the open turn, when `turn_id` is absent or names it; a CLI that does not settle in time is stopped.
    pub fn interrupt(self: &Rc<Self>, turn_id: Option<&str>) -> Promise<()> {
        let open = self.events.turn_id();
        if open.is_none() || json::non_empty(turn_id).is_some_and(|turn_id| open.as_deref() != Some(turn_id)) {
            return Promise::resolved(());
        }
        let session = self.clone();
        rt::spawn(async move {
            session.interrupted.set(true);
            session.events.cancel_requests();
            // Flush the parked permission responses before sending cancel.
            permission_answers_written().await;
            session.peer().notify("session/cancel", Some(json!({ "sessionId": session.provider_session_id() })));
            let prompts: Vec<_> = session.prompts.borrow().values().cloned().collect();
            let settled = async {
                promise::all_settled(prompts).await;
                Ok(())
            };
            if with_deadline(settled, DeadlineOptions::new("Antigravity cancel", AGENT_HOST_DEADLINES.cancel_ms)).await.is_err() {
                session.stop().await;
            }
        })
    }

    /// Close the conversation and stop the CLI. Every call answers the same stop.
    pub fn stop(self: &Rc<Self>) -> Promise<()> {
        let stopping = self.stopping.borrow().clone();
        if let Some(stopping) = stopping {
            return stopping;
        }
        let session = self.clone();
        let stopping = rt::spawn(async move { session.close().await });
        self.stopping.replace(Some(stopping.clone()));
        stopping
    }

    async fn close(&self) {
        self.interrupted.set(true);
        self.events.cancel_requests();
        self.revoke_grant();
        permission_answers_written().await;
        let params = json!({ "sessionId": self.provider_session_id() });
        if self.events.turn_id().is_some() {
            self.peer().notify("session/cancel", Some(params.clone()));
        }
        let closes = self.capabilities.borrow().session_capabilities.as_ref().is_some_and(|session| matches!(session.close, Some(Some(_))));
        if !self.session_id.borrow().is_empty() && closes && !self.connection().has_exited() {
            let _ = self.peer().request("session/close", Some(params), AcpRequestOptions::timeout(AGENT_HOST_DEADLINES.interrupt_child_ms)).await;
        }
        self.connection().stop().await;
    }
}
