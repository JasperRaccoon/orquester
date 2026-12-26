//! Port of apps/daemon/src/agent-host/adapters/antigravity/index.ts
//!
//! Agent host: the Antigravity adapter, over Google's `agy acp` and the login the CLI holds on this host.
pub mod config;
pub mod events;
pub mod session;

use self::config::DEFAULT_MODEL;
use self::session::AntigravitySession;
use indexmap::IndexMap;
use orq_adapter_codex_6::agent_host::adapters::codex::event_queue::{AsyncEventQueue, EventQueueOptions};
use orq_adapters_1::agent_host::adapters::pending::pending_status_message;
use orq_agent_host_boxes_1::agent_host::adapter::{
    AdapterContext, AdapterMethods, AgentAdapter, ApprovalResponseOptions, RefreshSnapshotInput, RollbackTarget, RuntimeEventStream, SendTurnInput,
    SendTurnResult, SessionCatalog, StartSessionInput, StopSessionOptions, UserInputResponseOptions,
};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    AdapterCapabilities, AgentAdapterId, ApprovalDecision, ProviderAuth, ProviderAuthStatus, ProviderCompaction, ProviderSession, ProviderSnapshot,
    ProviderSnapshotStatus, RuntimeEvent, SessionModelSwitch, ThreadSnapshot,
};
use rt::abort::AbortController;
use rt::{Error, Promise, Result};
use serde_json::{Map, Value};
use std::borrow::Cow;
use std::cell::RefCell;
use std::rc::{Rc, Weak};

const CAPABILITIES: AdapterCapabilities = AdapterCapabilities {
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
};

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
        command_catalog_note: None,
        skills: Vec::new(),
        workspace_snapshots: None,
        usage_limits: None,
        version_advisory: None,
        capabilities: CAPABILITIES,
    }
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
}

impl AgentAdapter for AntigravityAdapter {
    fn id(&self) -> AgentAdapterId {
        AgentAdapterId::Antigravity
    }
    fn capabilities(&self) -> Rc<AdapterCapabilities> {
        Rc::new(CAPABILITIES)
    }
    fn methods(&self) -> AdapterMethods {
        AdapterMethods { session_catalog: true, ..Default::default() }
    }

    fn start_session(&self, input: StartSessionInput) -> Promise<Result<ProviderSession>> {
        todo!()
    }
    fn send_turn(&self, input: SendTurnInput) -> Promise<Result<SendTurnResult>> {
        todo!()
    }
    fn interrupt_turn(&self, thread_id: &str, turn_id: Option<&str>) -> Promise<Result<()>> {
        todo!()
    }
    fn respond_to_approval(&self, thread_id: &str, request_id: &str, decision: ApprovalDecision, _options: ApprovalResponseOptions) -> Promise<Result<()>> {
        todo!()
    }
    fn respond_to_user_input(&self, thread_id: &str, request_id: &str, answers: Map<String, Value>, options: UserInputResponseOptions) -> Promise<Result<()>> {
        todo!()
    }
    fn compact(&self, thread_id: &str) -> Promise<Result<()>> {
        todo!()
    }
    fn session_catalog(&self, thread_id: &str) -> Promise<Result<Option<SessionCatalog>>> {
        let session = self.session(thread_id);
        Promise::resolved(Ok(session.map(|session| SessionCatalog { slash_commands: session.config.slash_commands(), skills: Vec::new() })))
    }
    /// Always empty: ACP has no transcript read.
    fn read_thread(&self, thread_id: &str) -> Promise<Result<ThreadSnapshot>> {
        Promise::resolved(Ok(ThreadSnapshot { thread_id: thread_id.to_owned(), turns: Vec::new() }))
    }
    fn rollback_thread(&self, _thread_id: &str, _num_turns: i64, _target: Option<RollbackTarget>) -> Promise<Result<Option<ProviderSession>>> {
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
        todo!()
    }
    /// Every call answers the first one's teardown, which ends the event stream last.
    fn stop_all(&self) -> Promise<Result<()>> {
        todo!()
    }

    /// Only an explicit refresh (no `background`) opens the disposable session the model list needs.
    fn refresh_snapshot(&self, input: RefreshSnapshotInput) -> Promise<Result<ProviderSnapshot>> {
        todo!()
    }
    fn pending_snapshot(&self, checked_at: &str) -> ProviderSnapshot {
        pending_antigravity_snapshot(checked_at)
    }
    fn events(&self) -> Rc<dyn RuntimeEventStream> {
        self.events.clone()
    }
}
