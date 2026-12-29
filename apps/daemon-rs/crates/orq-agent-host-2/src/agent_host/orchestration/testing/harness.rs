//! Port of apps/daemon/src/agent-host/orchestration/testing/harness.ts
//!
//! Agent host: the orchestration test harness.
//!
//! Ported in spirit from T3 Code (MIT): `apps/server/integration/OrchestrationEngineHarness.integration.ts` (`waitForReceipt` /
//! `drainProviderRuntime`: the handles a test waits on instead of sleeping).
//!
//! Wires a real orchestrator onto the in-memory fakes, a scripted adapter and a manual clock, and hands back the drain seams. No test that uses it
//! needs a timeout to pass.
use super::fakes::{
    FakeCheckpointService, FakeIngestion, FakeThreadStore, MemoryLaunchConfigStore, Override, RecordingLogger, TestClock, create_fake_checkpoint_service,
    create_fake_ingestion, create_fake_thread_store, create_memory_launch_config_store, create_recording_logger, create_test_clock, create_test_id_gen,
};
use super::scripted_adapter::{ScriptedAdapter, ScriptedAdapterOptions, create_scripted_adapter};
use indexmap::IndexMap;
use orq_agent_host_1::agent_host::services::{ProviderRefreshInput, ProviderSnapshotRegistry};
use orq_agent_host_boxes_1::agent_host::adapter::AgentAdapter;
use orq_agent_host_index_1::agent_host::index::ThreadIndex;
use orq_agent_host_orchestration_1::agent_host::orchestration::fork::ForkHandoffStore;
use orq_agent_host_orchestration_1::agent_host::orchestration::launch_profile::{FetchLaunchProfile, LaunchProfileAnswer};
use orq_agent_host_orchestration_2::agent_host::orchestration::liveness::{LivenessRegistryOptions, create_liveness_registry};
use orq_agent_host_orchestration_4::agent_host::orchestration::orchestrator::{
    AsyncPredicate, DetailedRefresh, HostProviderSnapshotRegistry, HostThreadStore, Orchestrator, OrchestratorOptions, OrchestratorSecrets, ResolveHomeInput,
    ThreadSubscription, TurnStartedInput, create_orchestrator,
};
use orq_agent_host_store_1::agent_host::orchestration::ownership::ThreadOwnership;
use orq_agent_host_support_1::agent_host::host_protocol::{
    CreateHostThreadRequest, HostThreadBox, HostThreadCreateFields, HostThreadProfile, HostThreadResume, HostThreadServerPool, ThreadLaunchProfileResponse,
};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    AccountHome, AccountHomeKind, AgentAdapterId, DomainEvent, HISTORICAL_RAW_SOURCE, ProviderSnapshot, RuntimeEvent, ThreadSnapshot,
};
use rt::events::Subscription;
use rt::{Error, LocalBoxFuture, Promise, Result};
use serde_json::{Value, json};
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

/// [`create_test_host`]'s options. Every one absent by default.
#[derive(Clone, Default)]
pub struct TestHostOptions {
    /// Empty: one scripted `claude`. The first is [`TestHost::adapter`].
    pub adapters: IndexMap<AgentAdapterId, Rc<ScriptedAdapter>>,
    /// Reuse a fake store from an earlier host, to assert a restart. [`create_test_host_on`] runs on another store and ignores this.
    pub store: Option<Rc<FakeThreadStore>>,
    pub continuation_enabled: Option<Rc<dyn Fn(&str) -> bool>>,
    pub is_thread_closed: Option<Rc<dyn Fn(&str) -> bool>>,
    /// `Some(false)` leaves the gate shut so queue-before-ready can be asserted.
    pub open_gate: Option<bool>,
    /// Reuse a launch-config store, to assert what survives a host restart.
    pub launch_configs: Option<Rc<MemoryLaunchConfigStore>>,
    /// The production thread-index interface.
    pub index: Option<Rc<dyn ThreadIndex>>,
    /// Told on every host-initiated interrupt.
    pub on_turn_interrupt: Option<Rc<dyn Fn(&str)>>,
    /// The session-tool list moved and needs a restart at the next idle point.
    pub session_tools_stale: Option<Rc<dyn Fn(&str) -> bool>>,
    /// The user's autocompact limits, read at every ensure.
    pub auto_compact_limits: Option<Rc<dyn Fn(AgentAdapterId) -> LocalBoxFuture<'static, Result<IndexMap<String, i64>>>>>,
    /// boxes: told of every live turn start (a box thread's config-change mark).
    pub on_turn_started: Option<Rc<dyn Fn(TurnStartedInput) -> Result<()>>>,
    /// The orchestrator's `secrets` option (fork links, MCP App answers).
    pub secrets: Option<Rc<dyn OrchestratorSecrets>>,
    /// Where a transcript fork's handoff waits (default: in memory).
    pub fork_handoffs: Option<Rc<dyn ForkHandoffStore>>,
    /// Agent Profiles: the daemon's refresh before a profile thread's session start. Default: a daemon that answers the thread's launch config as it
    /// stands (the same version, nothing moved).
    pub launch_profile: Option<FetchLaunchProfile>,
    /// Host updates: the threads this host owns, and whether it retires.
    pub ownership: Option<Rc<ThreadOwnership>>,
    /// Host updates: told of every release.
    pub on_thread_released: Option<Rc<dyn Fn(&str) -> Result<()>>>,
    /// Host updates: what an adoption stops of the previous owner's processes.
    pub stop_foreign_provider_processes: Option<Rc<dyn Fn(&str) -> LocalBoxFuture<'static, Result<()>>>>,
}

/// [`TestHost::create_thread`]'s input. Every field absent by default.
#[derive(Clone, Debug, Default)]
pub struct TestThreadInput {
    /// `None`: `thread-1`.
    pub thread_id: Option<String>,
    /// `None`: the host's adapter's id.
    pub ref_id: Option<String>,
    /// `None`: `/work/project`.
    pub cwd: Option<String>,
    /// `None`: `acc1`.
    pub account_id: Option<String>,
    /// `None`: `account`.
    pub home: Option<AccountHomeKind>,
    /// create-time resume, for both resume paths.
    pub resume: Option<HostThreadResume>,
    pub launch_env: Option<IndexMap<String, String>>,
    pub unset_env: Option<Vec<String>>,
    pub home_path: Option<String>,
    pub server_pool: Option<HostThreadServerPool>,
    pub profile: Option<HostThreadProfile>,
    pub box_: Option<HostThreadBox>,
}

/// The harness's snapshot registry: holds what a test [`set`](Self::set)s and probes nothing.
#[derive(Default)]
pub struct StubSnapshotRegistry {
    /// Replaces `apply_usage_limits`, which does nothing by itself.
    pub on_usage_limits: Override<dyn Fn(AgentAdapterId, &RuntimeEvent)>,
    /// Every cwd an overlay was asked for, in order.
    pub overlays: RefCell<Vec<String>>,
    snapshots: RefCell<IndexMap<AgentAdapterId, Rc<ProviderSnapshot>>>,
}
impl StubSnapshotRegistry {
    /// The adapter's snapshot from now on. Tells no listener.
    pub fn set(&self, snapshot: ProviderSnapshot) {
        self.snapshots.borrow_mut().insert(snapshot.id, Rc::new(snapshot));
    }
}
impl ProviderSnapshotRegistry for StubSnapshotRegistry {
    fn all(&self) -> Vec<Rc<ProviderSnapshot>> {
        self.snapshots.borrow().values().cloned().collect()
    }
    fn get(&self, adapter_id: AgentAdapterId) -> Option<Rc<ProviderSnapshot>> {
        self.snapshots.borrow().get(&adapter_id).cloned()
    }
    fn refresh(&self, adapter_id: AgentAdapterId, _input: ProviderRefreshInput) -> Promise<Result<Rc<ProviderSnapshot>>> {
        Promise::resolved(self.get(adapter_id).ok_or_else(|| Error::new(format!("no snapshot for {}", adapter_id.as_str()))))
    }
    fn ensure_workspace_snapshot(&self, _adapter_id: AgentAdapterId, cwd: &str) {
        self.overlays.borrow_mut().push(cwd.to_owned());
    }
    fn apply_usage_limits(&self, adapter_id: AgentAdapterId, event: &RuntimeEvent) {
        if let Some(replacement) = self.on_usage_limits.get() {
            replacement(adapter_id, event);
        }
    }
    fn on_change(&self, _listener: Rc<dyn Fn(AgentAdapterId)>) -> Subscription {
        Subscription::new(|| {})
    }
}
impl HostProviderSnapshotRegistry for StubSnapshotRegistry {
    fn refresh_detailed(&self, adapter_id: AgentAdapterId, input: ProviderRefreshInput) -> Promise<Result<DetailedRefresh>> {
        let refreshing = self.refresh(adapter_id, input);
        rt::spawn(async move { Ok(DetailedRefresh { snapshot: refreshing.await?, changed: false }) })
    }
}

/// A test host. `S` is the store the orchestrator runs on: the in-memory fake ([`create_test_host`]) unless what is under test is another store's own
/// path (`TestHost<dyn HostThreadStore>`, [`create_test_host_on`]). A clone is the same host.
pub struct TestHost<S: ?Sized = FakeThreadStore> {
    pub orchestrator: Rc<dyn Orchestrator>,
    /// The first of [`Self::adapters`].
    pub adapter: Rc<ScriptedAdapter>,
    pub adapters: IndexMap<AgentAdapterId, Rc<ScriptedAdapter>>,
    pub store: Rc<S>,
    pub ingestion: Rc<FakeIngestion>,
    pub checkpoints: Rc<FakeCheckpointService>,
    pub snapshots: Rc<StubSnapshotRegistry>,
    pub logger: Rc<RecordingLogger>,
    pub launch_configs: Rc<MemoryLaunchConfigStore>,
    pub clock: Rc<TestClock>,
    /// Every event published to subscribers, in order.
    pub published: Rc<RefCell<Vec<Rc<DomainEvent>>>>,
}
impl<S: ?Sized> Clone for TestHost<S> {
    fn clone(&self) -> Self {
        Self {
            orchestrator: self.orchestrator.clone(),
            adapter: self.adapter.clone(),
            adapters: self.adapters.clone(),
            store: self.store.clone(),
            ingestion: self.ingestion.clone(),
            checkpoints: self.checkpoints.clone(),
            snapshots: self.snapshots.clone(),
            logger: self.logger.clone(),
            launch_configs: self.launch_configs.clone(),
            clock: self.clock.clone(),
            published: self.published.clone(),
        }
    }
}
impl<S: ?Sized> TestHost<S> {
    /// Create a thread and record what it publishes in [`Self::published`]. Answers its id.
    pub async fn create_thread(&self, input: TestThreadInput) -> Result<String> {
        let thread_id = input.thread_id.unwrap_or_else(|| "thread-1".to_owned());
        self.orchestrator
            .create_thread(CreateHostThreadRequest {
                fields: HostThreadCreateFields {
                    thread_id: thread_id.clone(),
                    project_path: "/work/project".to_owned(),
                    cwd: input.cwd.unwrap_or_else(|| "/work/project".to_owned()),
                    title: "Test thread".to_owned(),
                    ref_id: input.ref_id.unwrap_or_else(|| self.adapter.id().as_str().to_owned()),
                    account_id: input.account_id.unwrap_or_else(|| "acc1".to_owned()),
                    home: Some(input.home.unwrap_or(AccountHomeKind::Account)),
                    model_selection: Some(json!({ "model": "test-model" })),
                    runtime_mode: Some(json!("approval-required")),
                    resume: input.resume,
                    launch_env: input.launch_env,
                    unset_env: input.unset_env,
                    home_path: input.home_path.filter(|path| !path.is_empty()),
                    server_pool: input.server_pool,
                    box_: input.box_,
                    ..Default::default()
                },
                profile_id: input.profile.as_ref().map(|profile| Some(profile.profile_id.clone())),
                profile: input.profile.map(Some),
            })
            .await?;
        let published = self.published.clone();
        self.orchestrator
            .subscribe(&thread_id, ThreadSubscription::new(Rc::new(move |events| published.borrow_mut().extend(events.iter().cloned()))))
            .await?;
        Ok(thread_id)
    }
    /// The orchestrator's drain.
    pub async fn settle(&self) -> Result<()> {
        self.orchestrator.drain().await
    }
    /// The boot reconcile, settled.
    pub async fn boot(&self) {
        self.orchestrator.reconcile().await;
        self.settle().await.unwrap();
    }
    /// End every adapter's stream, then stop the orchestrator.
    pub async fn stop(&self) -> Result<()> {
        for scripted in self.adapters.values() {
            scripted.close();
        }
        self.orchestrator.stop().await
    }
}

/// A host on the in-memory store, its gate open unless the options say otherwise.
pub fn create_test_host(options: TestHostOptions) -> TestHost {
    let store = options.store.clone().unwrap_or_else(create_fake_thread_store);
    build_test_host(store.clone(), store, options)
}

/// A host on `store`: the real one (`create_thread_store`), or a test's own.
pub fn create_test_host_on(store: Rc<dyn HostThreadStore>, options: TestHostOptions) -> TestHost<dyn HostThreadStore> {
    build_test_host(store.clone(), store, options)
}

/// `store` and `orchestrated` are one store, typed as the test sees it and as the orchestrator does.
fn build_test_host<S: ?Sized>(store: Rc<S>, orchestrated: Rc<dyn HostThreadStore>, options: TestHostOptions) -> TestHost<S> {
    let clock = create_test_clock(1_700_000_000_000);
    let logger = create_recording_logger();
    let checkpoints = create_fake_checkpoint_service();
    let snapshots = Rc::new(StubSnapshotRegistry::default());
    let launch_configs = options.launch_configs.unwrap_or_else(create_memory_launch_config_store);
    let liveness = create_liveness_registry(LivenessRegistryOptions { clock: Some(clock.clone()), probe: None });

    let mut adapters = options.adapters;
    if adapters.is_empty() {
        adapters.insert(
            AgentAdapterId::Claude,
            create_scripted_adapter(ScriptedAdapterOptions { id: Some(AgentAdapterId::Claude), ..Default::default() }),
        );
    }
    let adapter = adapters[0].clone();
    let known: Vec<AgentAdapterId> = adapters.keys().copied().collect();

    // Weak: the orchestrator holds what reads this.
    let slot: Rc<RefCell<Option<Weak<dyn Orchestrator>>>> = Rc::default();
    let late = |slot: &Rc<RefCell<Option<Weak<dyn Orchestrator>>>>| slot.borrow().as_ref().and_then(Weak::upgrade);
    let ingestion = create_fake_ingestion(Some({
        let slot = slot.clone();
        Rc::new(move |thread_id: &str, events| {
            let appended = late(&slot).map(|orchestrator| orchestrator.ingestion_sink(thread_id, events));
            Box::pin(async move {
                match appended {
                    Some(appended) => appended.await,
                    None => Ok(()),
                }
            })
        })
    }));

    let launch_profile = options.launch_profile.unwrap_or_else(|| {
        let launch_configs = launch_configs.clone();
        Rc::new(move |thread_id: &str, _, _| {
            let config = launch_configs.entries.borrow().get(thread_id).cloned().unwrap_or_default();
            let answer = match config.profile {
                // A launch config that lost its profile: a daemon that cannot help (the start refuses).
                None => LaunchProfileAnswer::Unavailable { reason: "the test daemon knows no profile".to_owned() },
                profile => LaunchProfileAnswer::Launch {
                    launch: ThreadLaunchProfileResponse {
                        profile,
                        launch_env: config.launch_env,
                        unset_env: config.unset_env,
                        home_path: config.home_path,
                        server_pool: config.server_pool,
                        fallback: None,
                    },
                },
            };
            Box::pin(async move { answer })
        })
    });

    let at_once = |predicate: Rc<dyn Fn(&str) -> bool>| -> AsyncPredicate {
        Rc::new(move |id| {
            let answer = predicate(id);
            Box::pin(async move { Ok(answer) })
        })
    };
    let orchestrator = create_orchestrator(OrchestratorOptions {
        store: orchestrated,
        ingestion: ingestion.clone(),
        checkpoints: checkpoints.clone(),
        liveness,
        snapshots: snapshots.clone(),
        adapters: Rc::new(RefCell::new(adapters.iter().map(|(id, adapter)| (*id, adapter.clone() as Rc<dyn AgentAdapter>)).collect())),
        logger: logger.clone(),
        adapter_for_ref_id: Rc::new(move |ref_id| known.iter().copied().find(|id| id.as_str() == ref_id)),
        // Mirrors `main`: the daemon's resolved `home_path` is the authority.
        resolve_home: {
            let slot = slot.clone();
            Rc::new(move |input: ResolveHomeInput| {
                let launch = late(&slot).and_then(|orchestrator| orchestrator.launch_config(&input.thread_id));
                let ResolveHomeInput { home: kind, account_id, .. } = input;
                let path = launch.and_then(|launch| launch.home_path.clone()).unwrap_or_else(|| format!("/tmp/home/{account_id}"));
                let account_id = (kind == AccountHomeKind::Account).then_some(account_id);
                Box::pin(async move { Ok(AccountHome { kind, account_id, path }) })
            })
        },
        continuation_enabled: options.continuation_enabled.map(at_once),
        is_thread_closed: options.is_thread_closed.map(at_once),
        launch_configs: launch_configs.clone(),
        fork_handoffs: options.fork_handoffs,
        clock: Some(clock.clone()),
        ids: Some(create_test_id_gen()),
        index: options.index,
        on_turn_interrupt: options.on_turn_interrupt,
        session_tools_stale: options.session_tools_stale,
        auto_compact_limits: options.auto_compact_limits,
        on_turn_ended: None,
        on_turn_started: options.on_turn_started,
        on_thread_deleted: None,
        launch_profile: Some(launch_profile),
        secrets: options.secrets,
        ownership: options.ownership,
        on_event_taken: None,
        on_thread_released: options.on_thread_released,
        stop_foreign_provider_processes: options.stop_foreign_provider_processes,
    });
    *slot.borrow_mut() = Some(Rc::downgrade(&orchestrator));

    if options.open_gate != Some(false) {
        orchestrator.open_gate();
    }

    TestHost { orchestrator, adapter, adapters, store, ingestion, checkpoints, snapshots, logger, launch_configs, clock, published: Rc::default() }
}

/// A host-originated domain event as ingestion hands it over, not yet stamped with its `seq`. A payload its type cannot hold is a mistake of the test.
#[track_caller]
pub fn domain_event(event_id: &str, thread_id: &str, at: &str, r#type: &str, payload: Value) -> DomainEvent {
    let event = json!({
        "seq": 0, "eventId": event_id, "threadId": thread_id, "type": r#type, "payload": payload, "occurredAt": at,
        "commandId": null, "causationEventId": null, "metadata": {},
    });
    let read: DomainEvent = serde_json::from_value(event).unwrap();
    assert!(read.event_type().is_some(), "{type}: {}", rt::json::stringify(&read));
    read
}

/// A session state the provider reported, through the sink. Nothing is settled after it.
pub async fn session_set<S: ?Sized>(host: &TestHost<S>, thread_id: &str, session: Value) {
    thread_local!(static SEQ: Cell<i64> = const { Cell::new(0) });
    SEQ.set(SEQ.get() + 1);
    let event_id = format!("thread-event-{}", SEQ.get());
    let event = domain_event(&event_id, thread_id, &host.clock.now_iso(), "thread.session-set", json!({ "session": session }));
    host.orchestrator.ingestion_sink(thread_id, vec![event]).await.unwrap();
}

/// The provider finished its turn: a session leaving `running` settles every unsettled turn; the child stays live. Then a drain.
pub async fn complete_turn<S: ?Sized>(host: &TestHost<S>, thread_id: &str) {
    session_set(host, thread_id, json!({ "status": "ready", "activeTurnId": null })).await;
    host.settle().await.unwrap();
}

/// An activity row through the sink: `activity`'s fields over an info row of no turn, made now.
pub async fn push_activity<S: ?Sized>(host: &TestHost<S>, thread_id: &str, activity: Value) {
    let at = host.clock.now_iso();
    let mut row = json!({
        "kind": "activity", "tone": "info", "summary": activity["activityKind"], "payload": {}, "turnId": null, "createdAt": at, "updatedAt": at,
    });
    row.as_object_mut().unwrap().extend(activity.as_object().unwrap().clone());
    let event_id = format!("ingest-{}", activity["id"].as_str().unwrap());
    let event = domain_event(&event_id, thread_id, &at, "thread.activity-appended", json!({ "activity": row }));
    host.orchestrator.ingestion_sink(thread_id, vec![event]).await.unwrap();
}

/// An approval request, parked the way ingestion parks one.
pub async fn open_approval<S: ?Sized>(host: &TestHost<S>, request_id: &str, thread_id: &str) {
    let row = json!({
        "id": format!("approval:{request_id}"), "tone": "approval", "activityKind": "approval.requested", "summary": "Run a command?",
        "payload": { "requestId": request_id, "requestKind": "command" },
    });
    push_activity(host, thread_id, row).await;
}

/// What an adapter's `project_history` makes of `snapshot`, every event stamped `created_at`.
pub fn history_events(snapshot: &ThreadSnapshot, created_at: &str) -> Vec<RuntimeEvent> {
    let mut out = vec![];
    for turn in &snapshot.turns {
        let id = &turn.id;
        let mut push = |suffix: &str, r#type: &str, payload: Value, more: Value| {
            let mut event = json!({
                "eventId": format!("h-{id}-{suffix}"), "threadId": snapshot.thread_id, "createdAt": created_at, "turnId": id, "type": r#type,
                "payload": payload, "raw": { "source": HISTORICAL_RAW_SOURCE, "payload": null },
            });
            event.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
            out.push(serde_json::from_value(event).unwrap());
        };
        push("start", "turn.started", json!({}), json!({}));
        for (index, item) in turn.items.iter().enumerate() {
            let item_type = if item["role"] == "user" { "user_message" } else { "assistant_message" };
            let payload = json!({ "itemType": item_type, "status": "completed", "title": item["text"], "detail": item["text"] });
            push(&index.to_string(), "item.completed", payload, json!({ "itemId": format!("h-{id}-{index}") }));
        }
        push("end", "turn.completed", json!({ "state": "completed", "tokenUsage": { "usageStatus": "unavailable" } }), json!({}));
    }
    out
}

#[cfg(test)]
#[path = "harness_test.rs"]
mod harness_test;
