//! Port of apps/daemon/src/agent-host/adapters/codex/seam-testing.ts
//!
//! Codex adapter, test support: the orchestrator seam. The real orchestrator and the real ingestion over the real Codex adapter and session, driving
//! the scripted mock `codex app-server` ([`super::testing`]), so a test reads what the HOST did with a frame (the rows in the log, the thread's
//! pending requests), not just what the adapter emitted.
use super::testing::{MockCodexServer, MockConfig, MockReceived, MockTurnScript, create_fake_context, write_mock_codex_server};
use async_trait::async_trait;
use indexmap::IndexMap;
use orq_adapter_codex_6::agent_host::adapters::codex::create_codex_adapter;
use orq_agent_host_1::agent_host::services::{ProviderRefreshInput, ProviderSnapshotRegistry};
use orq_agent_host_2::agent_host::orchestration::testing::{
    FakeThreadStore, create_fake_checkpoint_service, create_fake_thread_store, create_memory_launch_config_store, create_recording_logger,
    create_test_clock, create_test_id_gen,
};
use orq_agent_host_boxes_1::agent_host::adapter::{
    AdapterMcpApps, AdapterMethods, AgentAdapter, ApprovalResponseOptions, ForkConversationInput, ForkConversationResult, GoalCommandOptions,
    GoalCommandResult, HostGoalCommand, RecycleIdleServersResult, RefreshSnapshotInput, RollbackTarget, RuntimeEventStream, SendTurnInput,
    SendTurnResult, SessionCatalog, StartSessionInput, StopSessionOptions, UserInputResponseOptions,
};
use orq_agent_host_ingestion_2::agent_host::ingestion::{IngestionOptions, create_ingestion};
use orq_agent_host_orchestration_2::agent_host::orchestration::liveness::{LivenessRegistryOptions, create_liveness_registry};
use orq_agent_host_orchestration_4::agent_host::orchestration::orchestrator::{
    DetailedRefresh, HostProviderSnapshotRegistry, Orchestrator, OrchestratorOptions, ResolveHomeInput, create_orchestrator,
};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    AccountHome, AccountHomeKind, AdapterCapabilities, AgentAdapterId, ApprovalDecision, DomainEvent, DomainEventBody, ProviderSession,
    ProviderSnapshot, RuntimeEvent, ThreadActivityItem, ThreadSnapshot,
};
use rt::abort::AbortController;
use rt::events::{Emitter, Subscription};
use rt::fs::{RmOptions, sync};
use rt::{Deferred, Error, LocalBoxFuture, Promise, Result};
use serde_json::{Map, Value};
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

/// One teardown step of the calling test.
pub type Cleanup = Box<dyn FnOnce() -> LocalBoxFuture<'static, Result<()>>>;

/// The adapter's events the consumer is done with: an event counts as handled once the consumer asks for the next one. The orchestrator's loop awaits
/// all of an event's handling (`settle_stranded_questions` after a `turn.completed` included) before it pulls again, so a test waits on what the host
/// has DONE, not on a sleep.
#[derive(Default)]
struct Handled {
    events: RefCell<Vec<Rc<RuntimeEvent>>>,
    receipts: Emitter<Rc<RuntimeEvent>>,
}

/// No cached snapshot: the host's version gate reads an unknown version as in range.
struct NoSnapshots;
impl ProviderSnapshotRegistry for NoSnapshots {
    fn all(&self) -> Vec<Rc<ProviderSnapshot>> {
        Vec::new()
    }
    fn get(&self, _adapter_id: AgentAdapterId) -> Option<Rc<ProviderSnapshot>> {
        None
    }
    fn refresh(&self, _adapter_id: AgentAdapterId, _input: ProviderRefreshInput) -> Promise<Result<Rc<ProviderSnapshot>>> {
        Promise::resolved(Err(Error::new("no snapshot in this test")))
    }
    fn ensure_workspace_snapshot(&self, _adapter_id: AgentAdapterId, _cwd: &str) {}
    fn apply_usage_limits(&self, _adapter_id: AgentAdapterId, _event: &RuntimeEvent) {}
    fn on_change(&self, _listener: Rc<dyn Fn(AgentAdapterId)>) -> Subscription {
        Subscription::new(|| {})
    }
}
impl HostProviderSnapshotRegistry for NoSnapshots {
    fn refresh_detailed(&self, _adapter_id: AgentAdapterId, _input: ProviderRefreshInput) -> Promise<Result<DetailedRefresh>> {
        Promise::resolved(Err(Error::new("no snapshot in this test")))
    }
}

/// The adapter's stream, each event in [`Handled`] once the consumer pulls again.
struct TrackedEvents {
    source: Rc<dyn RuntimeEventStream>,
    handled: Rc<Handled>,
    /// The event the consumer has in hand.
    yielded: RefCell<Option<Rc<RuntimeEvent>>>,
}
#[async_trait(?Send)]
impl RuntimeEventStream for TrackedEvents {
    async fn next(&self) -> Result<Option<RuntimeEvent>> {
        if let Some(event) = self.yielded.take() {
            self.handled.events.borrow_mut().push(event.clone());
            self.handled.receipts.emit(&event);
        }
        let event = self.source.next().await?;
        *self.yielded.borrow_mut() = event.clone().map(Rc::new);
        Ok(event)
    }
    fn return_(&self) {
        self.yielded.take();
        self.source.return_();
    }
}

/// TS's `{ ...adapter, events }`.
struct TrackedAdapter {
    adapter: Rc<dyn AgentAdapter>,
    events: Rc<TrackedEvents>,
}
impl AgentAdapter for TrackedAdapter {
    fn id(&self) -> AgentAdapterId {
        self.adapter.id()
    }
    fn capabilities(&self) -> Rc<AdapterCapabilities> {
        self.adapter.capabilities()
    }
    fn methods(&self) -> AdapterMethods {
        self.adapter.methods()
    }
    fn start_session(&self, input: StartSessionInput) -> Promise<Result<ProviderSession>> {
        self.adapter.start_session(input)
    }
    fn start_rewound_session(&self, input: StartSessionInput, target: RollbackTarget) -> Promise<Result<ProviderSession>> {
        self.adapter.start_rewound_session(input, target)
    }
    fn send_turn(&self, input: SendTurnInput) -> Promise<Result<SendTurnResult>> {
        self.adapter.send_turn(input)
    }
    fn interrupt_turn(&self, thread_id: &str, turn_id: Option<&str>) -> Promise<Result<()>> {
        self.adapter.interrupt_turn(thread_id, turn_id)
    }
    fn respond_to_approval(&self, thread_id: &str, request_id: &str, decision: ApprovalDecision, options: ApprovalResponseOptions) -> Promise<Result<()>> {
        self.adapter.respond_to_approval(thread_id, request_id, decision, options)
    }
    fn respond_to_user_input(&self, thread_id: &str, request_id: &str, answers: Map<String, Value>, options: UserInputResponseOptions) -> Promise<Result<()>> {
        self.adapter.respond_to_user_input(thread_id, request_id, answers, options)
    }
    fn compact(&self, thread_id: &str) -> Promise<Result<()>> {
        self.adapter.compact(thread_id)
    }
    fn background_tasks(&self, thread_id: &str, tool_use_id: Option<&str>) -> Promise<Result<bool>> {
        self.adapter.background_tasks(thread_id, tool_use_id)
    }
    fn stop_task(&self, thread_id: &str, task_id: &str) -> Promise<Result<()>> {
        self.adapter.stop_task(thread_id, task_id)
    }
    fn session_catalog(&self, thread_id: &str) -> Promise<Result<Option<SessionCatalog>>> {
        self.adapter.session_catalog(thread_id)
    }
    fn goal_command(&self, thread_id: &str, command: HostGoalCommand, options: GoalCommandOptions) -> Promise<Result<GoalCommandResult>> {
        self.adapter.goal_command(thread_id, command, options)
    }
    fn read_thread(&self, thread_id: &str) -> Promise<Result<ThreadSnapshot>> {
        self.adapter.read_thread(thread_id)
    }
    fn project_history(&self, snapshot: &ThreadSnapshot) -> Result<Vec<RuntimeEvent>> {
        self.adapter.project_history(snapshot)
    }
    fn rollback_thread(&self, thread_id: &str, num_turns: i64, target: Option<RollbackTarget>) -> Promise<Result<Option<ProviderSession>>> {
        self.adapter.rollback_thread(thread_id, num_turns, target)
    }
    fn fork_conversation(&self, input: ForkConversationInput) -> Promise<Result<ForkConversationResult>> {
        self.adapter.fork_conversation(input)
    }
    fn list_sessions(&self) -> Vec<ProviderSession> {
        self.adapter.list_sessions()
    }
    fn has_session(&self, thread_id: &str) -> bool {
        self.adapter.has_session(thread_id)
    }
    fn background_task_live(&self, thread_id: &str, task_id: &str) -> Option<bool> {
        self.adapter.background_task_live(thread_id, task_id)
    }
    fn wants_session_restart(&self, thread_id: &str) -> bool {
        self.adapter.wants_session_restart(thread_id)
    }
    fn stop_session(&self, thread_id: &str, options: StopSessionOptions) -> Promise<Result<()>> {
        self.adapter.stop_session(thread_id, options)
    }
    fn prepare_user_end(&self, thread_id: &str) -> Promise<Result<()>> {
        self.adapter.prepare_user_end(thread_id)
    }
    fn sweep_ended_session(&self, thread_id: &str) -> Promise<Result<()>> {
        self.adapter.sweep_ended_session(thread_id)
    }
    fn recycle_idle_servers(&self, pool_key: Option<&str>) -> Promise<Result<RecycleIdleServersResult>> {
        self.adapter.recycle_idle_servers(pool_key)
    }
    fn stop_all(&self) -> Promise<Result<()>> {
        self.adapter.stop_all()
    }
    fn refresh_snapshot(&self, input: RefreshSnapshotInput) -> Promise<Result<ProviderSnapshot>> {
        self.adapter.refresh_snapshot(input)
    }
    fn pending_snapshot(&self, checked_at: &str) -> ProviderSnapshot {
        self.adapter.pending_snapshot(checked_at)
    }
    fn mcp_apps(&self) -> Option<Rc<dyn AdapterMcpApps>> {
        self.adapter.mcp_apps()
    }
    fn events(&self) -> Rc<dyn RuntimeEventStream> {
        self.events.clone()
    }
}

/// `adapter` with its stream counted in the answered [`Handled`].
fn track_handled(adapter: Rc<dyn AgentAdapter>) -> (Rc<dyn AgentAdapter>, Rc<Handled>) {
    let handled = Rc::new(Handled::default());
    let events = Rc::new(TrackedEvents { source: adapter.events(), handled: handled.clone(), yielded: RefCell::default() });
    (Rc::new(TrackedAdapter { adapter, events }), handled)
}

/// One host with the Codex adapter over a mock peer. Used as `Rc<OrchestratedCodex>`; made by [`orchestrated_codex`].
pub struct OrchestratedCodex {
    pub orchestrator: Rc<dyn Orchestrator>,
    store: Rc<FakeThreadStore>,
    server: MockCodexServer,
    /// The real adapter with its stream counted in `handled`.
    adapter: Rc<dyn AgentAdapter>,
    handled: Rc<Handled>,
    abort: AbortController,
    /// `orchestrator.consume(adapter)`.
    consumed: Promise<()>,
    stopped: Cell<bool>,
}
impl OrchestratedCodex {
    /// The one thread's (`thread-1`) log, as the store holds it.
    pub fn log(&self) -> Vec<Rc<DomainEvent>> {
        self.store.logs.borrow().get("thread-1").cloned().unwrap_or_default()
    }
    /// Every frame the mock peer received, in the order it read them.
    pub fn received(&self) -> Result<Vec<MockReceived>> {
        self.server.received()
    }
    /// Resolves once the host has handled an event that `matches` (already, or the next one).
    pub async fn wait_for_handled(&self, matches: impl Fn(&RuntimeEvent) -> bool) {
        let mut read = 0;
        loop {
            let unread: Vec<Rc<RuntimeEvent>> = self.handled.events.borrow()[read..].to_vec();
            read += unread.len();
            if unread.iter().any(|event| matches(event)) {
                return;
            }
            let next = Deferred::new();
            let receipt = next.clone();
            self.handled.receipts.once(move |_| {
                receipt.resolve(());
            });
            next.promise().await;
        }
    }
    /// A round trip to the mock: it has read every frame sent before.
    pub async fn provider_barrier(&self) -> Result<()> {
        self.adapter.read_thread("thread-1").await?;
        Ok(())
    }
    /// Stops the adapter, then the host. A second call does nothing.
    pub async fn stop(&self) -> Result<()> {
        if self.stopped.replace(true) {
            return Ok(());
        }
        self.adapter.stop_all().await?;
        self.consumed.clone().await;
        self.orchestrator.stop().await?;
        self.abort.abort();
        Ok(())
    }
}

/// One host with the Codex adapter over a mock peer that runs `script` for every turn. `cleanups` is the calling test's teardown list, to be run
/// last first: the removal of the mock's temp dir and the host's stop are pushed there.
pub async fn orchestrated_codex(script: MockTurnScript, cleanups: &mut Vec<Cleanup>) -> Result<Rc<OrchestratedCodex>> {
    let server = write_mock_codex_server(MockConfig::turns([script]))?;
    let dir = server.dir.clone();
    cleanups.push(Box::new(move || Box::pin(async move { sync::rm(&dir, RmOptions::RECURSIVE_FORCE) })));
    let bin = server.bin.clone();
    let fake = create_fake_context(|context| {
        context.resolve_bin = Rc::new(move |_| {
            let bin = bin.clone();
            Box::pin(async move { Ok(Some(bin)) })
        });
    });
    let (adapter, handled) = track_handled(create_codex_adapter(fake.context).await?);

    let clock = create_test_clock(1_700_000_000_000);
    let ids = create_test_id_gen();
    let store = create_fake_thread_store();
    let liveness = create_liveness_registry(LivenessRegistryOptions { clock: Some(clock.clone()), probe: None });
    // Weak: the orchestrator holds the ingestion, and this its sink.
    let slot: Rc<RefCell<Option<Weak<dyn Orchestrator>>>> = Rc::default();
    let ingestion = create_ingestion(IngestionOptions {
        sink: {
            let slot = slot.clone();
            Rc::new(move |thread_id: &str, events| {
                let orchestrator = slot.borrow().as_ref().and_then(Weak::upgrade);
                let appended = orchestrator.map(|orchestrator| orchestrator.ingestion_sink(thread_id, events));
                Box::pin(async move {
                    match appended {
                        Some(appended) => appended.await,
                        None => Ok(()),
                    }
                })
            })
        },
        liveness: liveness.clone(),
        clock: Some(clock.clone()),
        id_gen: Some(ids.clone()),
        thread_context: None,
        placeholder_checkpoint: None,
        on_account_event: None,
        logger: None,
        session_tool_names: None,
        secrets: None,
    });
    let orchestrator = create_orchestrator(OrchestratorOptions {
        store: store.clone(),
        ingestion,
        checkpoints: create_fake_checkpoint_service(),
        liveness,
        snapshots: Rc::new(NoSnapshots),
        adapters: Rc::new(RefCell::new(IndexMap::from([(AgentAdapterId::Codex, adapter.clone())]))),
        logger: create_recording_logger(),
        adapter_for_ref_id: Rc::new(|ref_id| (ref_id == "codex").then_some(AgentAdapterId::Codex)),
        resolve_home: Rc::new(|ResolveHomeInput { home, account_id, .. }| {
            let path = format!("/tmp/home/{account_id}");
            let account_id = (home == AccountHomeKind::Account).then_some(account_id);
            Box::pin(async move { Ok(AccountHome { kind: home, account_id, path }) })
        }),
        continuation_enabled: None,
        is_thread_closed: None,
        launch_configs: create_memory_launch_config_store(),
        fork_handoffs: None,
        clock: Some(clock),
        ids: Some(ids),
        index: None,
        on_turn_interrupt: None,
        session_tools_stale: None,
        auto_compact_limits: None,
        on_turn_ended: None,
        on_turn_started: None,
        on_thread_deleted: None,
        launch_profile: None,
        secrets: None,
        ownership: None,
        on_thread_released: None,
        stop_foreign_provider_processes: None,
    });
    *slot.borrow_mut() = Some(Rc::downgrade(&orchestrator));
    orchestrator.open_gate();
    let consumed = orchestrator.consume(adapter.clone());

    let host = Rc::new(OrchestratedCodex { orchestrator, store, server, adapter, handled, abort: fake.abort, consumed, stopped: Cell::new(false) });
    let stopping = host.clone();
    cleanups.push(Box::new(move || Box::pin(async move { stopping.stop().await })));
    Ok(host)
}

/// The activity rows a log appended, in order.
pub fn activities_of(log: &[Rc<DomainEvent>]) -> Vec<ThreadActivityItem> {
    log.iter()
        .filter_map(|event| match &event.body {
            DomainEventBody::ThreadActivityAppended(payload) => Some((*payload.activity).clone()),
            _ => None,
        })
        .collect()
}

#[cfg(test)]
#[path = "seam_testing_test.rs"]
mod seam_testing_test;
