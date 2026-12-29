//! Port of apps/daemon/src/agent-host/adapters/codex/session.ts (lines 214-242, 575-722, 1645-1665, 2817-2915, 3037-3092, 3352-3382): the start,
//! the stop, the exit, stderr, and the emit and deadline plumbing.
use super::state::required_str;
use super::{CodexInterruptOptions, CodexSession};
use async_trait::async_trait;
use orq_adapter_codex_3::agent_host::adapters::codex::generated::ClientNotificationMethod;
use orq_adapter_codex_3::agent_host::adapters::codex::protocol::{
    CodexPeer, CodexPeerHandlers, CodexPeerOptions, CodexServerRequest, CodexTransportClosedError, describe_error,
};
use orq_adapter_codex_3::agent_host::adapters::codex::usage::CompleteTurnOptions;
use orq_adapter_codex_4::agent_host::adapters::codex::normalise::RuntimeEventDraft;
use orq_agent_host_boxes_1::agent_host::adapter::AdapterLogger;
use orq_agent_host_boxes_1::agent_host::boxes::BoxSpawnInput;
use orq_agent_host_session_tools_1::agent_host::support::spawn::{
    ChildExitReason, ProviderChild, SpawnProviderChildOptions, describe_exit, exit_outcome, spawn_provider_child,
};
use orq_agent_host_support_1::agent_host::support::stderr::{ClassifiedStderrLine, StderrLineClass};
use orq_agent_host_support_2::agent_host::support::deadline::{AGENT_HOST_DEADLINES, DeadlineOptions, with_deadline};
use orq_agent_host_support_2::agent_host::support::provider_leftovers::{ProviderLeftovers, ProviderLeftoversLogger, ProviderLeftoversOptions};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    MCP_APP_EXTENSION_ID, MCP_APP_MIME_TYPE, ProviderRefs, ProviderSession, ProviderSessionStatus, RuntimeErrorClass, RuntimeErrorPayload,
    RuntimeEventBody, RuntimeItemStatus, RuntimeSessionState, RuntimeTaskCompletedStatus, RuntimeTurnState, RuntimeWarningPayload,
    SessionExitedPayload, SessionStartedPayload, SessionStateChangedPayload, TaskAgentLinkage, TaskCompletedPayload, ThreadStartedPayload,
    TurnCompletedPayload,
};
use rt::{Error, Promise, Result, json, str16};
use serde_json::{Value, json};
use std::borrow::Cow;
use std::future::Future;
use std::rc::{Rc, Weak};

const HOST_CLIENT_VERSION: &str = "1";

/// The credential fields of Codex's login frames (`account/login/start` params, the refresh answer).
const CODEX_AUTH_FRAME_FIELDS: [&str; 4] = ["accessToken", "apiKey", "idToken", "refreshToken"];

/// A frame as the raw log may keep it: the credentials of `account/login/start`'s params and of the answer to
/// `account/chatgptAuthTokens/refresh` (a `{id, result}` with no method) replaced BEFORE the frame leaves the session, so no later stage can
/// write them out: the raw log's own scrub (`store/raw_log.rs`) is the second line, not the only one. Anything else passes as is.
fn redact_codex_auth_frame(frame: &Value) -> Cow<'_, Value> {
    let mut out = Cow::Borrowed(frame);
    for section in ["params", "result"] {
        for field in CODEX_AUTH_FRAME_FIELDS {
            if json::get_str(&out, &[section, field]).is_some() {
                out.to_mut()[section][field] = "[redacted]".into();
            }
        }
    }
    out
}

/// The adapter's logger, for the leftover sweep.
struct LeftoversLogger(Rc<dyn AdapterLogger>);
impl ProviderLeftoversLogger for LeftoversLogger {
    fn debug(&self, line: &str) {
        self.0.debug(line, None);
    }
    fn warn(&self, line: &str) {
        self.0.warn(line, None);
    }
}

/// The session as its [`CodexPeer`]'s owner.
struct PeerHandlers(Weak<CodexSession>);
#[async_trait(?Send)]
impl CodexPeerHandlers for PeerHandlers {
    // Both through the MCP App hold: a frame that arrives while an app's resource is read waits for it, in order (`receive_notification`).
    async fn on_request(&self, request: CodexServerRequest) -> Result<Value> {
        let Some(session) = self.0.upgrade() else { return Err(CodexTransportClosedError::new("session stopped").into()) };
        let frames = session.frames.clone();
        frames.offer_async(move || session.handle_server_request(request)).await
    }
    fn on_notification(&self, method: &str, params: Option<&Value>) -> Result<()> {
        let Some(session) = self.0.upgrade() else { return Ok(()) };
        session.receive_notification(method, Rc::new(params.cloned().unwrap_or_default()))
    }
    fn on_unknown_frame(&self, frame: &Value, reason: &str) {
        // Surfaced, NEVER dropped by a catch-all. A warning never ends an active turn.
        if let Some(session) = self.0.upgrade() {
            session.warn(format!("codex: {reason}"), Some(frame.clone()));
        }
    }
    fn on_malformed_line(&self, line: &str, error: &Error) {
        if let Some(session) = self.0.upgrade() {
            session.warn(format!("codex: unparseable line ({})", describe_error(error)), Some(str16::slice(line, 0, 500).into()));
        }
    }
}

impl CodexSession {
    /// Spawn the child, handshake, then `thread/resume` or `thread/start`.
    ///
    /// Every wait here is bounded and an expired deadline KILLS the child rather than leaving the thread `starting` forever.
    pub fn start(self: &Rc<Self>) -> Promise<Result<ProviderSession>> {
        let session = self.clone();
        rt::spawn(async move { session.open_session().await })
    }

    async fn open_session(self: &Rc<Self>) -> Result<ProviderSession> {
        // Exactly `app-server`. The registry row's `--yolo` is the terminal CLI's flag (`app-server` does not take it); the runtime mode rides
        // the protocol instead: `approvalPolicy`, `approvalsReviewer` and the sandbox go on `thread/start`, on `thread/resume` and on every
        // `turn/start`.
        let options = &self.options;
        let (command, args, env, cwd) = (options.bin.clone(), vec!["app-server".to_owned()], options.env.clone(), options.cwd.clone());
        let child = match &options.box_ {
            // boxes: in the box, detached, so a dropped link reattaches rather than ending the thread.
            Some(box_) => {
                box_.launch.spawn(BoxSpawnInput { command, args, env, env_unset: box_.env_unset.clone(), cwd, kill_grace_ms: None, detached: true })
            }
            None => spawn_provider_child(SpawnProviderChildOptions { command, args, env, cwd, kill_grace_ms: None })?,
        };
        self.child.replace(Some(child.clone()));
        // What the app-server leaves in its own group is stopped whenever it ends, its own exit included, not only a stop's group kill
        // (`support/provider_leftovers.rs`). Not in a box.
        if options.box_.is_none() {
            let leftovers = ProviderLeftovers::new(ProviderLeftoversOptions {
                env: options.env.clone(),
                label: "codex".to_owned(),
                logger: Rc::new(LeftoversLogger(options.context.logger.clone())),
            });
            self.leftovers.replace(Some(leftovers.clone()));
            leftovers.watch_group(child.pid).detach();
        }
        self.watch_stderr(&child);
        let (session, exited) = (self.clone(), child.exited.clone());
        rt::spawn(async move {
            if exited.is_settled() {
                // A `then` never runs where it is written.
                rt::promise::after_microtasks(1).await;
            }
            session.handle_exit(&exited.await);
        })
        .detach();

        let (log_raw_frame, thread_id) = (options.context.log_raw_frame.clone(), self.thread_id.clone());
        let peer = CodexPeer::new(CodexPeerOptions {
            stdin: child.stdin.clone(),
            stdout: child.stdout.clone(),
            handlers: Rc::new(PeerHandlers(self.me.clone())),
            on_frame: Some(Rc::new(move |direction, frame| {
                log_raw_frame(&thread_id, &json!({ "direction": direction.as_str(), "frame": redact_codex_auth_frame(frame) }));
            })),
        });
        self.peer.replace(Some(peer.clone()));

        self.set_status(ProviderSessionStatus::Starting);
        self.emit_body(RuntimeEventBody::SessionStarted(SessionStartedPayload { message: None, resume: options.resume_cursor.clone() }));

        let initialize = self
            .request(
                "initialize",
                json!({
                    "clientInfo": { "name": "orquester", "title": "Orquester", "version": HOST_CLIENT_VERSION },
                    "capabilities": {
                        "experimentalApi": true,
                        "requestAttestation": false,
                        // MCP Apps (SEP-1724 extension negotiation): Codex's MCP client declares the UI extension to the
                        // user's servers only when its own client does, so servers attach their UI resources and Codex names them on the call's
                        // item.
                        "extensions": { MCP_APP_EXTENSION_ID: { "mimeTypes": [MCP_APP_MIME_TYPE] } },
                    },
                }),
                AGENT_HOST_DEADLINES.handshake_ms,
            )
            .await?;
        // `initialized` takes no params; the server rejects an explicit null.
        peer.notify(ClientNotificationMethod::Initialized, None);
        // boxes: the box holds no `auth.json`: log the app-server in with a brokered access token.
        if let Some(box_) = &options.box_ {
            self.login_box(box_).await?;
        }

        let home = initialize.get("codexHome").and_then(Value::as_str);
        if let Some(profile) = &options.profile
            && home != Some(&profile.codex_home)
            && home != profile.codex_home_real.as_deref()
        {
            // A profile thread that is not running in its prepared home would load the account's global setup: refuse it
            // rather than warn.
            return Err(Error::new(
                "This chat's Agent Profile could not be applied: Codex did not start in the profile's prepared home, so the agent was not started.",
            ));
        }
        if let Some(requested) = &options.codex_home
            && home != Some(requested)
        {
            // `codexHome` comes back on `initialize` in 0.154.0: a cheap way to verify a CODEX_HOME override actually landed (fixtures README
            // obs. 18).
            let mut detail = json!({ "requested": requested });
            if let Some(actual) = initialize.get("codexHome") {
                detail["actual"] = actual.clone();
            }
            self.warn("codex is using a different CODEX_HOME than this account's home", Some(detail));
        }

        self.resolve_session_tools_server_name().await;
        // boxes: the thread's own MCP servers move to the host (`codex_box_mcp_overrides`).
        if let Some(box_) = &options.box_ {
            self.resolve_box_mcp_servers(box_).await?;
        }
        if let Some(profile) = &options.profile {
            self.resolve_profile_skills(profile).await?;
        }
        self.open_thread().await?;
        self.set_status(ProviderSessionStatus::Ready);
        Ok(self.summary())
    }

    /// Stop the session on purpose. Settles everything first, then waits for the child's end. Idempotent: every call shares the first's
    /// promise. Never fails.
    pub fn stop(self: &Rc<Self>) -> Promise<()> {
        let closed = self.closed_promise.borrow().clone();
        if let Some(closed) = closed {
            return closed;
        }
        self.host_initiated_close.set(true);
        let session = self.clone();
        let closed = rt::spawn(async move {
            // A wedged interrupt must not stop the kill.
            let _ = session.interrupt_turn(None, CodexInterruptOptions::default()).await;
            session.settle_pending_requests();
            let peer = session.peer.borrow().clone();
            if let Some(peer) = peer {
                peer.close("session stopped");
            }
            let child = session.child.borrow().clone();
            if let Some(child) = child.filter(|child| !child.has_exited()) {
                child.kill().await;
            }
        });
        self.closed_promise.replace(Some(closed.clone()));
        closed
    }

    /// The whole rule in one place: a dead child never leaves a running turn. Every parked request is failed (each card's one `withdrawn`
    /// row), the open items close, the turn is settled, every live task is closed `stopped`, and only THEN is `session.exited` emitted.
    fn handle_exit(self: &Rc<Self>, reason: &ChildExitReason) {
        if self.exit_handled.replace(true) {
            return;
        }
        let leftovers = self.leftovers.borrow().clone();
        if let Some(leftovers) = leftovers {
            leftovers.sweep().detach();
        }
        self.disarm_liveness_watchdog();
        // The child that held the credential is gone.
        if let Some(tools) = &self.options.session_tools {
            (tools.revoke)();
        }
        // What the child said before it went is written first, in order: a capture in flight lets go (its call completes without its app) and every
        // frame that waited for it is handled now.
        self.frames.close();

        let outcome = exit_outcome(reason, self.host_initiated_close.get());
        let failed = outcome.status == RuntimeSessionState::Error;
        let excerpt = str16::trim(&self.stderr.excerpt()).to_owned();

        // 0. Fail every request still parked on the dead transport (each card's one `withdrawn` row, on its own stamps) and make every later call
        //    fail fast. FIRST, as Claude's, Grok's and OpenCode's teardowns withdraw theirs before the turn settles: a question on the dying turn is
        //    closed as nobody's answer ("Question cancelled"), not left for the host's dismissal at that turn's end.
        let peer = self.peer.borrow().clone();
        if let Some(peer) = peer {
            peer.close(&describe_exit(reason));
        }
        self.fail_pending_requests(&format!("codex exited: {}", describe_exit(reason)));
        // A `/goal` still waiting for its home to settle included: nothing will settle it now.
        self.release_goal_waiters(true);

        // 1. Close every item the dead child left `inProgress`. A SIGTERM'd child writes not one further byte (fixtures README obs. 16), so no
        //    `item/completed` is ever coming and the timeline would keep a command row spinning for ever. Before the turn row, so the
        //    tool never outlives the turn that owns it.
        for draft in self.normaliser.close_open_items(RuntimeItemStatus::Failed, None, None) {
            self.emit(draft);
        }

        // 2. Settle the in-flight turn: `interrupted` when the stream simply ended, `failed` with the first captured failure when it ended in error.
        let turn_id = self.active_turn_id.borrow().clone();
        if let Some(turn_id) = turn_id {
            let mut payload = TurnCompletedPayload::new(if failed { RuntimeTurnState::Failed } else { RuntimeTurnState::Interrupted });
            payload.token_usage = Some(self.usage.complete_turn(&turn_id, CompleteTurnOptions { interrupted: true, ..Default::default() }));
            if failed {
                payload.error_message = Some(self.last_error.borrow().clone().unwrap_or_else(|| describe_exit(reason)));
            }
            self.emit(RuntimeEventDraft {
                turn_id: Some(turn_id.clone()),
                provider_refs: Some(ProviderRefs { provider_turn_id: Some(turn_id), ..Default::default() }),
                ..RuntimeEventDraft::new(RuntimeEventBody::TurnCompleted(payload))
            });
            self.active_turn_id.take();
            self.normaliser.note_turn_settled();
        }
        self.asked_item_ids.take();
        self.file_changes_by_item.take();
        self.child_requests.take();
        self.normaliser.forget_agents();

        // 3. Close every live task; the roster folds `stopped` to `interrupted`.
        self.close_live_tasks();

        // 4. Only now the exit itself: an error's reason ends with the (redacted) stderr tail, which is what explains it.
        let mut exit_reason = outcome.reason;
        if failed {
            let parts = [exit_reason.unwrap_or_default(), excerpt];
            exit_reason = Some(parts.into_iter().filter(|part| !part.is_empty()).collect::<Vec<_>>().join("\n"));
            self.last_error.replace(exit_reason.clone());
        }
        self.set_status(if failed { ProviderSessionStatus::Error } else { ProviderSessionStatus::Stopped });
        // Recovery is `thread/resume` against the persisted rollout file: the conversation survives the process (fixtures README observation 16).
        let recoverable = self.provider_thread_id.borrow().is_some();
        self.emit_body(RuntimeEventBody::SessionExited(SessionExitedPayload { reason: exit_reason, recoverable, exit_kind: outcome.exit_kind }));
        (self.options.on_closed)(self);
    }

    /// Every live task closed `stopped`, and the registry emptied.
    pub(super) fn close_live_tasks(&self) {
        let tasks = self.live_tasks.borrow().clone();
        for task in tasks.into_values() {
            let mut payload = TaskCompletedPayload::new(task.task_id, RuntimeTaskCompletedStatus::Stopped);
            payload.linkage = TaskAgentLinkage { agent_id: task.agent_id.clone(), agent_path: task.agent_path, ..Default::default() };
            self.emit(RuntimeEventDraft { agent_id: task.agent_id, ..RuntimeEventDraft::new(RuntimeEventBody::TaskCompleted(payload)) });
        }
        self.live_tasks.take();
    }

    fn surface_stderr(&self, lines: Vec<ClassifiedStderrLine>) {
        for ClassifiedStderrLine { text, class } in lines {
            match class {
                StderrLineClass::Drop => {}
                StderrLineClass::Error => {
                    self.emit_body(RuntimeEventBody::RuntimeError(RuntimeErrorPayload::new(text, RuntimeErrorClass::ProviderError)));
                }
                StderrLineClass::Warning => self.warn(text, None),
            }
        }
    }

    fn watch_stderr(&self, child: &ProviderChild) {
        let me = self.me.clone();
        child.stderr.on_data(move |chunk| {
            if let Some(session) = me.upgrade() {
                session.surface_stderr(session.stderr.push(chunk));
            }
        });
        let me = self.me.clone();
        child.stderr.on_end(move || {
            if let Some(session) = me.upgrade() {
                session.surface_stderr(session.stderr.flush());
            }
        });
    }

    /// Emit `thread.started` exactly once per provider thread.
    ///
    /// `thread/start` answers the id AND fires a `thread/started` notification, while `thread/resume` answers the id and fires nothing (it sends
    /// `thread/goal/cleared` instead). Announcing from the response covers both, and this guard is what stops the `thread/start` path emitting
    /// twice.
    pub(super) fn announce_thread(&self, provider_thread_id: &str) {
        if self.announced_thread_id.borrow().as_deref() == Some(provider_thread_id) {
            return;
        }
        self.announced_thread_id.replace(Some(provider_thread_id.to_owned()));
        self.emit_body(RuntimeEventBody::ThreadStarted(ThreadStartedPayload { provider_thread_id: provider_thread_id.to_owned() }));
    }

    pub(super) fn emit(&self, draft: RuntimeEventDraft) {
        self.updated_at.replace(self.options.context.clock.now_iso());
        (self.options.emit)(draft);
    }

    pub(super) fn emit_body(&self, body: RuntimeEventBody) {
        self.emit(RuntimeEventDraft::new(body));
    }

    /// A `runtime.warning`.
    pub(super) fn warn(&self, message: impl Into<String>, detail: Option<Value>) {
        self.emit_body(RuntimeEventBody::RuntimeWarning(RuntimeWarningPayload { message: message.into(), detail, reason: None, resets_at: None }));
    }

    pub(super) fn set_status(&self, status: ProviderSessionStatus) {
        if self.status.get() == status {
            return;
        }
        self.status.set(status);
        let (state, reason) = match status {
            ProviderSessionStatus::Starting => (RuntimeSessionState::Starting, None),
            ProviderSessionStatus::Ready => (RuntimeSessionState::Ready, None),
            ProviderSessionStatus::Running => (RuntimeSessionState::Running, None),
            ProviderSessionStatus::Stopped => (RuntimeSessionState::Stopped, None),
            ProviderSessionStatus::Error => (RuntimeSessionState::Error, self.last_error.borrow().clone()),
        };
        self.emit_body(RuntimeEventBody::SessionStateChanged(SessionStateChangedPayload { state, reason, detail: None }));
    }

    pub(super) fn require_peer(&self) -> Result<Rc<CodexPeer>> {
        let peer = self.peer.borrow().clone().filter(|peer| !peer.is_closed());
        peer.ok_or_else(|| Error::new(format!("codex session for thread {} is not connected", self.thread_id)))
    }

    pub(super) fn require_provider_thread_id(&self) -> Result<String> {
        let id = self.provider_thread_id.borrow().clone();
        id.ok_or_else(|| Error::new(format!("codex session for thread {} has no provider thread", self.thread_id)))
    }

    /// One request, on the wire before this returns, under the deadline `codex <method>`. The reply is what the peer sent, as it came: read only
    /// what is needed of it, so an answer of another shape elsewhere loses nothing.
    pub(super) fn request(&self, method: &str, params: Value, timeout_ms: i64) -> Promise<Result<Value>> {
        match self.require_peer() {
            Ok(peer) => self.request_on(&peer, method, params, timeout_ms),
            Err(error) => Promise::resolved(Err(error)),
        }
    }

    /// [`Self::request`] through a peer taken earlier, which may have closed since.
    pub(super) fn request_on(&self, peer: &CodexPeer, method: &str, params: Value, timeout_ms: i64) -> Promise<Result<Value>> {
        self.bounded(peer.request_raw(method, Some(params)), timeout_ms, method)
    }

    /// Timeouts kill the child so an expired operation cannot leave a session starting.
    fn bounded<T: Clone + 'static>(&self, work: impl Future<Output = Result<T>> + 'static, timeout_ms: i64, label: &str) -> Promise<Result<T>> {
        let (me, expired) = (self.me.clone(), format!("codex {label} timed out after {timeout_ms}ms"));
        let options = DeadlineOptions::new(format!("codex {label}"), timeout_ms).signal(self.options.context.signal.clone()).on_timeout(move || {
            let Some(session) = me.upgrade() else { return };
            session.last_error.replace(Some(expired));
            let child = session.child.borrow().clone();
            if let Some(child) = child {
                child.kill().detach();
            }
        });
        with_deadline(work, options)
    }

    /// The thread a `thread/start`, `thread/resume` or `thread/fork` answered with becomes this session's.
    pub(super) fn adopt_thread(&self, response: &Value) -> Result<()> {
        // NOT `{threadId}`: `result.thread.id` (fixtures README observation 1).
        let id = required_str(response, &["thread", "id"])?;
        self.provider_thread_id.replace(Some(id.to_owned()));
        self.history_mode.replace(json::get(response, &["thread", "historyMode"]).and_then(|mode| json::from_ref(mode).ok()).unwrap_or_default());
        self.announce_thread(id);
        Ok(())
    }
}
