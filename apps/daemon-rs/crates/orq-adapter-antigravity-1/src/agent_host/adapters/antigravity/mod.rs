//! Port of apps/daemon/src/agent-host/adapters/antigravity/index.ts
//!
//! Agent host: the Antigravity adapter, over Google's `agy acp` and the login the CLI holds on this host.
pub mod config;
pub mod events;
pub mod session;

use self::config::{AntigravityConfig, DEFAULT_MODEL};
use self::session::{AntigravityInit, AntigravitySession, CLIENT_INFO, SIGN_IN, failure_message, initialize, permission_answers_written};
use indexmap::IndexMap;
use orq_adapter_codex_6::agent_host::adapters::codex::event_queue::{AsyncEventQueue, EventQueueOptions};
use orq_adapter_grok_1::agent_host::adapters::grok::acp::errors::AcpRpcError;
use orq_adapter_grok_1::agent_host::adapters::grok::acp::peer::AcpRequestOptions;
use orq_adapter_grok_3::agent_host::adapters::grok::acp::connection::{AcpConnection, AcpConnectionOptions};
use orq_adapters_1::agent_host::adapters::pending::pending_status_message;
use orq_agent_host_boxes_1::agent_host::adapter::{
    AdapterContext, AdapterMethods, AgentAdapter, ApprovalResponseOptions, BuildEnvInput, RefreshSnapshotInput, RollbackTarget, RuntimeEventStream, SendTurnInput,
    SendTurnResult, SessionCatalog, StartSessionInput, StopSessionOptions, UserInputResponseOptions,
};
use orq_agent_host_support_2::agent_host::support::deadline::AGENT_HOST_DEADLINES;
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    ANTIGRAVITY_ACP_ARGS, AccountHome, AccountHomeKind, AdapterCapabilities, AgentAdapterId, ApprovalDecision, InteractionMode, ProviderAuth, ProviderAuthStatus, ProviderCompaction, ProviderSession, ProviderSnapshot,
    ProviderSnapshotStatus, RuntimeEvent, SessionModelSwitch, ThreadSnapshot,
};
use rt::abort::{AbortController, AbortSignal};
use rt::fs::{self, RmOptions};
use rt::{Error, LocalBoxFuture, Promise, Result, json, path, promise};
use serde_json::{Map, Value, json};
use std::borrow::Cow;
use std::cell::RefCell;
use std::rc::{Rc, Weak};
use std::sync::LazyLock;

static CAPABILITIES: LazyLock<AdapterCapabilities> = LazyLock::new(|| AdapterCapabilities {
    session_model_switch: SessionModelSwitch::InSession,
    promptless_turn_continuation: None,
    supports_conversation_rollback: Some(false),
    supports_session_fork: Some(false),
    show_plan_mode_toggle: true,
    reports_context_window: true,
    compaction: ProviderCompaction::SlashCommand { command: Cow::Borrowed("/compact") },
    supports_background_tasks: None,
    supports_task_stop: None,
    approval_feedback_to_subagents: None,
    wakes_on_background_completion: None,
    background_shells_outlive_session: None,
    goals: None,
    origin: rt::Origin::ordered(&["sessionModelSwitch", "showPlanModeToggle", "reportsContextWindow", "supportsConversationRollback", "supportsSessionFork"]),
});

/// The snapshot before anything was probed: what the registry reads at construction. No I/O.
pub fn pending_antigravity_snapshot(checked_at: &str) -> ProviderSnapshot {
    ProviderSnapshot {
        id: AgentAdapterId::Antigravity,
        ref_ids: vec!["agy".to_owned()],
        installed: false,
        version: None,
        status: ProviderSnapshotStatus::Unknown,
        message: Some(pending_status_message("Antigravity")),
        auth: ProviderAuth::new(ProviderAuthStatus::Unknown),
        checked_at: checked_at.to_owned(),
        models: vec![DEFAULT_MODEL.clone()],
        slash_commands: Vec::new(),
        skills: Vec::new(),
        workspace_snapshots: None,
        usage_limits: None,
        capabilities: CAPABILITIES.clone(),
        origin: rt::Origin::ordered(&["id", "refIds", "installed", "version", "checkedAt"]),
    }
}

const NOT_INSTALLED: &str = "Install Antigravity CLI in Settings → Harnesses.";

/// One read of the CLI's state: its version, its login, and with `discover` its models too. `previous` is the last snapshot known: a check that
/// fails, or that does not `discover`, keeps its models while the CLI's version is the same. A failure once the CLI was found is a snapshot with
/// the status `error`.
async fn probe(context: &AdapterContext, signal: &AbortSignal, previous: Option<ProviderSnapshot>, discover: bool) -> Result<ProviderSnapshot> {
    let mut snapshot = pending_antigravity_snapshot(&context.clock.now_iso());
    let Some(command) = context.resolve_bin("agy").await? else {
        return Ok(ProviderSnapshot { status: ProviderSnapshotStatus::Error, message: Some(NOT_INSTALLED.to_owned()), ..snapshot });
    };
    snapshot.installed = true;
    // agy can create skill directories or run workspace hooks at session start. Catalog discovery has its own empty working directory and
    // never submits a prompt or receives a tools grant.
    let cwd = fs::mkdtemp(&path::join(&[&context.tmp_dir(), "agy-catalog-"])).await?;
    let mut connection = None;
    let checked = (!discover).then_some(previous.as_ref());
    let probed = probe_in(context, signal, checked, &command, &cwd, &mut snapshot, &mut connection).await;
    let answer = probed.unwrap_or_else(|error| {
        if error.downcast_ref::<AcpRpcError>().is_some_and(|error| error.code == -32000) {
            snapshot.auth = ProviderAuth { label: Some(SIGN_IN.clone()), ..ProviderAuth::new(ProviderAuthStatus::Unauthenticated) };
        }
        if let Some(previous) = previous {
            // The next check compares the version, so one this check could not read stays with the models it belongs to.
            snapshot.version = snapshot.version.or_else(|| previous.version.clone());
            if previous.version == snapshot.version {
                snapshot.models = previous.models;
            }
        }
        ProviderSnapshot { status: ProviderSnapshotStatus::Error, message: Some(failure_message(&error)), ..snapshot }
    });
    if let Some(connection) = connection {
        connection.stop().await;
    }
    fs::rm(&cwd, RmOptions::RECURSIVE_FORCE).await?;
    Ok(answer)
}

/// The part of [`probe`] whose failure is told in the snapshot. Leaves what it learned in `snapshot`, and its child in `connection`. `checked` is
/// the last known snapshot of a check that discovers no models.
async fn probe_in(
    context: &AdapterContext,
    signal: &AbortSignal,
    checked: Option<Option<&ProviderSnapshot>>,
    command: &str,
    cwd: &str,
    snapshot: &mut ProviderSnapshot,
    connection: &mut Option<Rc<AcpConnection>>,
) -> Result<ProviderSnapshot> {
    let config = Rc::new(AntigravityConfig::new());
    let env = context.build_env(BuildEnvInput {
        thread_id: "agy-catalog".to_owned(),
        home: AccountHome { kind: AccountHomeKind::System, account_id: None, path: String::new() },
        project_path: None,
        extra_env: None,
    })?;
    let logger = context.logger.clone();
    let child = AcpConnection::spawn(AcpConnectionOptions {
        on_warning: Some(Rc::new(move |message, _| logger.warn(message, None))),
        ..AcpConnectionOptions::new(command, ANTIGRAVITY_ACP_ARGS.map(str::to_owned).to_vec(), env, cwd, CLIENT_INFO.clone())
    })?;
    *connection = Some(child.clone());
    let stopped = child.clone();
    let listener = signal.on_abort(move |_| {
        let child = stopped.clone();
        rt::spawn(async move { child.stop().await }).detach();
    });
    let answer = async {
        signal.throw_if_aborted()?;
        let read = config.clone();
        child.peer.on_notification("session/update", move |params| read.update(params.get("update")).map(drop));
        let AntigravityInit { version, capabilities } = initialize(&child).await?;
        snapshot.version = Some(version.clone());
        let ready = ProviderSnapshot {
            status: ProviderSnapshotStatus::Ready,
            message: None,
            auth: ProviderAuth { label: Some("Antigravity CLI".to_owned()), ..ProviderAuth::new(ProviderAuthStatus::Authenticated) },
            ..snapshot.clone()
        };
        let options = || AcpRequestOptions::timeout(AGENT_HOST_DEADLINES.auth_probe_ms);
        if let Some(previous) = checked {
            // A periodic auth check never opens a conversation or changes Google's model selection.
            child.peer.request("session/list", Some(json!({ "cwd": cwd })), options()).await?;
            let same = previous.filter(|previous| previous.version.as_ref() == Some(&version));
            let (models, slash_commands) =
                same.map_or_else(|| (vec![DEFAULT_MODEL.clone()], Vec::new()), |same| (same.models.clone(), same.slash_commands.clone()));
            return Ok(ProviderSnapshot { models, slash_commands, ..ready });
        }
        let response = child.peer.request("session/new", Some(json!({ "cwd": cwd, "mcpServers": [] })), options()).await?;
        let Some(session_id) = json::non_empty(json::get_str(&response, &["sessionId"])) else {
            return Err(Error::new("Missing Antigravity catalog session."));
        };
        config.load(&response);
        if config.discover_levels(&child.peer, session_id).await.is_err() {
            context.logger.warn("Antigravity could not list every model's thinking levels.", None);
        }
        if capabilities.session_capabilities.is_some_and(|session| matches!(session.close, Some(Some(_)))) {
            let options = AcpRequestOptions::timeout(AGENT_HOST_DEADLINES.interrupt_child_ms);
            let _ = child.peer.request("session/close", Some(json!({ "sessionId": session_id })), options).await;
        }
        Ok(ProviderSnapshot { models: config.models(), slash_commands: config.slash_commands(), ..ready })
    }
    .await;
    signal.off(listener);
    answer
}

/// The adapter. Private: the host and the tests know it as an [`AgentAdapter`]. No borrow of a field is held while a session, the queue or the
/// context is called.
struct AntigravityAdapter {
    me: Weak<AntigravityAdapter>,
    context: AdapterContext,
    /// By thread id.
    sessions: RefCell<IndexMap<String, Rc<AntigravitySession>>>,
    events: Rc<AsyncEventQueue<RuntimeEvent>>,
    /// Aborted by the first `stop_all`: no session starts after it, and a probe in flight ends.
    shutdown: AbortController,
    /// The probe in flight, which every refresh meanwhile answers.
    refreshing: RefCell<Option<Promise<Result<ProviderSnapshot>>>>,
    /// What the last probe answered.
    last: RefCell<Option<ProviderSnapshot>>,
    /// The one teardown, once started.
    stopping: RefCell<Option<Promise<Result<()>>>>,
}

/// The Antigravity adapter over `context`, an `AdapterFactory`. Starts nothing and never fails; a host abort stops every session.
pub async fn create_antigravity_adapter(context: AdapterContext) -> Result<Rc<dyn AgentAdapter>> {
    let logger = context.logger.clone();
    let events = Rc::new(AsyncEventQueue::new(EventQueueOptions::on_drop(move |count| {
        logger.warn(&format!("Antigravity dropped {count} events"), None);
    })));
    let adapter = Rc::new_cyclic(|me: &Weak<AntigravityAdapter>| AntigravityAdapter {
        me: me.clone(),
        context,
        sessions: RefCell::default(),
        events,
        shutdown: AbortController::new(),
        refreshing: RefCell::default(),
        last: RefCell::default(),
        stopping: RefCell::default(),
    });
    let me = adapter.me.clone();
    adapter.context.signal.on_abort(move |_| {
        if let Some(adapter) = me.upgrade() {
            adapter.stop_all().detach();
        }
    });
    Ok(adapter)
}

impl AntigravityAdapter {
    fn session(&self, thread_id: &str) -> Option<Rc<AntigravitySession>> {
        self.sessions.borrow().get(thread_id).cloned()
    }

    /// TS `get`.
    fn running(&self, thread_id: &str) -> Result<Rc<AntigravitySession>> {
        self.session(thread_id).ok_or_else(|| Error::new("Antigravity session is not running."))
    }

    /// Answers a parked request. As in TS, the CLI has the answer by the time the caller goes on: what it sends next comes after it.
    fn respond(&self, thread_id: &str, request_id: &str, decision: ApprovalDecision, answers: Option<Map<String, Value>>) -> Promise<Result<()>> {
        let answered = self.running(thread_id).and_then(|session| session.events.respond(request_id, decision, answers));
        rt::spawn(async move {
            if answered.is_ok() {
                permission_answers_written().await;
            }
            answered
        })
    }

    async fn start(self: Rc<Self>, input: StartSessionInput) -> Result<ProviderSession> {
        if input.box_.is_some() || input.profile.is_some() || input.home.kind != AccountHomeKind::System {
            return Err(Error::new("Antigravity requires a Global chat and the CLI login on this host."));
        }
        let Some(command) = self.context.resolve_bin("agy").await? else { return Err(Error::new(NOT_INSTALLED)) };
        let thread_id = input.thread_id.clone();
        if let Some(previous) = self.session(&thread_id) {
            previous.stop().await;
        }
        self.shutdown.signal().throw_if_aborted()?;
        let events = self.events.clone();
        let (me, id) = (self.me.clone(), thread_id.clone());
        let on_exit = move |exited: &Rc<AntigravitySession>| {
            let Some(adapter) = me.upgrade() else { return };
            if adapter.session(&id).is_some_and(|session| Rc::ptr_eq(&session, exited)) {
                adapter.sessions.borrow_mut().shift_remove(&id);
            }
        };
        let session = AntigravitySession::new(self.context.clone(), input, &command, Rc::new(move |event| events.push(event)), Rc::new(on_exit))?;
        self.sessions.borrow_mut().insert(thread_id, session.clone());
        match session.open().await {
            Ok(opened) => Ok(opened),
            Err(error) => {
                session.stop().await;
                Err(Error::new(failure_message(&error)))
            }
        }
    }
}

impl AgentAdapter for AntigravityAdapter {
    fn id(&self) -> AgentAdapterId {
        AgentAdapterId::Antigravity
    }
    fn capabilities(&self) -> Rc<AdapterCapabilities> {
        Rc::new(CAPABILITIES.clone())
    }
    fn methods(&self) -> AdapterMethods {
        AdapterMethods { session_catalog: true, ..Default::default() }
    }

    fn start_session(&self, input: StartSessionInput) -> Promise<Result<ProviderSession>> {
        match self.me.upgrade() {
            Some(adapter) => rt::spawn(adapter.start(input)),
            None => Promise::resolved(Err(Error::new("Antigravity session is not running."))),
        }
    }
    fn send_turn(&self, input: SendTurnInput) -> Promise<Result<SendTurnResult>> {
        let session = self.running(&input.thread_id);
        rt::spawn(async move {
            let sent = async { session?.send(input).await }.await;
            sent.map_err(|error| Error::new(failure_message(&error)))
        })
    }
    fn interrupt_turn(&self, thread_id: &str, turn_id: Option<&str>) -> Promise<Result<()>> {
        let interrupted = self.session(thread_id).map(|session| session.interrupt(turn_id));
        rt::spawn(async move {
            if let Some(interrupted) = interrupted {
                interrupted.await;
            }
            Ok(())
        })
    }
    fn respond_to_approval(&self, thread_id: &str, request_id: &str, decision: ApprovalDecision, _options: ApprovalResponseOptions) -> Promise<Result<()>> {
        self.respond(thread_id, request_id, decision, None)
    }
    fn respond_to_user_input(&self, thread_id: &str, request_id: &str, answers: Map<String, Value>, options: UserInputResponseOptions) -> Promise<Result<()>> {
        let answers = if options.cancel == Some(true) { Map::new() } else { answers };
        self.respond(thread_id, request_id, ApprovalDecision::Cancel, Some(answers))
    }
    fn compact(&self, thread_id: &str) -> Promise<Result<()>> {
        let input = SendTurnInput {
            thread_id: thread_id.to_owned(),
            input: "/compact".to_owned(),
            interaction_mode: InteractionMode::Default,
            attachments: Vec::new(),
            model_selection: None,
            continuation: None,
        };
        let sent = self.running(thread_id).map(|session| session.send(input));
        rt::spawn(async move { sent?.await.map(drop) })
    }
    fn session_catalog(&self, thread_id: &str) -> Promise<Result<Option<SessionCatalog>>> {
        let session = self.session(thread_id);
        Promise::resolved(Ok(session.map(|session| SessionCatalog { slash_commands: session.config.slash_commands(), skills: Vec::new() })))
    }
    /// Always empty: ACP has no transcript read.
    fn read_thread(&self, thread_id: &str) -> Promise<Result<ThreadSnapshot>> {
        Promise::resolved(Ok(ThreadSnapshot { thread_id: thread_id.to_owned(), turns: Vec::new() }))
    }
    fn rollback_thread(&self, _thread_id: &str, _num_turns: i64, _target: RollbackTarget) -> Promise<Result<Option<ProviderSession>>> {
        Promise::resolved(Err(Error::new("Antigravity cannot rewind a conversation.")))
    }

    fn list_sessions(&self) -> Vec<ProviderSession> {
        let sessions: Vec<_> = self.sessions.borrow().values().cloned().collect();
        sessions.iter().map(|session| session.snapshot()).collect()
    }
    fn has_session(&self, thread_id: &str) -> bool {
        self.sessions.borrow().contains_key(thread_id)
    }
    fn stop_session(&self, thread_id: &str, _options: StopSessionOptions) -> Promise<Result<()>> {
        let stopped = self.session(thread_id).map(|session| session.stop());
        rt::spawn(async move {
            if let Some(stopped) = stopped {
                stopped.await;
            }
            Ok(())
        })
    }
    /// Every call answers the first one's teardown, which ends the event stream last.
    fn stop_all(&self) -> Promise<Result<()>> {
        self.shutdown.abort();
        let stopping = self.stopping.borrow().clone();
        if let Some(stopping) = stopping {
            return stopping;
        }
        let sessions: Vec<_> = self.sessions.borrow().values().cloned().collect();
        let mut ends: Vec<LocalBoxFuture<'static, Result<()>>> = Vec::new();
        for session in sessions {
            let stopped = session.stop();
            ends.push(Box::pin(async move {
                stopped.await;
                Ok(())
            }));
        }
        let refreshing = self.refreshing.borrow().clone();
        if let Some(refreshing) = refreshing {
            ends.push(Box::pin(async move { refreshing.await.map(drop) }));
        }
        let events = self.events.clone();
        let stopping = rt::spawn(async move {
            promise::all(ends).await?;
            events.close();
            Ok(())
        });
        self.stopping.replace(Some(stopping.clone()));
        stopping
    }

    /// Only an explicit refresh (no `background`) opens the disposable session the model list needs.
    fn refresh_snapshot(&self, input: RefreshSnapshotInput) -> Promise<Result<ProviderSnapshot>> {
        let refreshing = self.refreshing.borrow().clone();
        if let Some(refreshing) = refreshing {
            return refreshing;
        }
        let signal = AbortSignal::any(&[self.shutdown.signal(), AbortSignal::timeout(AGENT_HOST_DEADLINES.handshake_ms)]);
        let discover = input.background.is_none();
        let previous = input.background.or_else(|| self.last.borrow().clone());
        let (context, me) = (self.context.clone(), self.me.clone());
        let probing = rt::spawn(async move {
            let snapshot = probe(&context, &signal, previous, discover).await;
            if let Some(adapter) = me.upgrade() {
                adapter.refreshing.take();
                if let Ok(snapshot) = &snapshot {
                    adapter.last.replace(Some(snapshot.clone()));
                }
            }
            snapshot
        });
        // A probe that waited for nothing is over already.
        if !probing.is_settled() {
            self.refreshing.replace(Some(probing.clone()));
        }
        probing
    }
    fn events(&self) -> Rc<dyn RuntimeEventStream> {
        self.events.clone()
    }
}

#[cfg(test)]
#[path = "index_test.rs"]
mod index_test;
#[cfg(test)]
#[path = "scripted_test.rs"]
mod scripted_test;
