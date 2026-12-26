//! Port of apps/daemon/src/agent-host/orchestration/testing/harness.ts
//!
//! Agent host: the orchestration test harness (spec §9).
//!
//! Ported in spirit from T3 Code (MIT): `apps/server/integration/OrchestrationEngineHarness.integration.ts` (`waitForReceipt` /
//! `drainProviderRuntime`: the handles a test waits on instead of sleeping).
//!
//! Wires a real orchestrator onto the in-memory fakes, a scripted adapter and a manual clock, and hands back the drain seams. No test that uses it
//! needs a timeout to pass.
use super::fakes::{FakeCheckpointService, FakeIngestion, FakeThreadStore, MemoryLaunchConfigStore, Override, RecordingLogger, TestClock};
use super::scripted_adapter::ScriptedAdapter;
use indexmap::IndexMap;
use orq_agent_host_1::agent_host::services::{ProviderRefreshInput, ProviderSnapshotRegistry};
use orq_agent_host_index_1::agent_host::index::ThreadIndex;
use orq_agent_host_orchestration_1::agent_host::orchestration::fork::ForkHandoffStore;
use orq_agent_host_orchestration_1::agent_host::orchestration::launch_profile::FetchLaunchProfile;
use orq_agent_host_orchestration_4::agent_host::orchestration::orchestrator::{
    HostProviderSnapshotRegistry, HostThreadStore, Orchestrator, OrchestratorSecrets, TurnStartedInput,
};
use orq_agent_host_store_1::agent_host::orchestration::ownership::ThreadOwnership;
use orq_agent_host_support_1::agent_host::host_protocol::{HostThreadProfile, HostThreadResume, HostThreadServerPool};
use orq_api_agent_chat_13::api_pkg::agent_chat::{AccountHomeKind, AgentAdapterId, DomainEvent, ProviderSnapshot, RuntimeEvent};
use rt::events::Subscription;
use rt::{LocalBoxFuture, Promise, Result};
use std::cell::RefCell;
use std::rc::Rc;

/// [`create_test_host`]'s options. Every one absent by default.
#[derive(Clone, Default)]
pub struct TestHostOptions {
    /// Empty: one scripted `claude`. The first is [`TestHost::adapter`].
    pub adapters: IndexMap<AgentAdapterId, Rc<ScriptedAdapter>>,
    /// Reuse a fake store from an earlier host, to assert a restart (§3.3). [`create_test_host_on`] runs on another store and ignores this.
    pub store: Option<Rc<FakeThreadStore>>,
    pub continuation_enabled: Option<Rc<dyn Fn(&str) -> bool>>,
    pub is_thread_closed: Option<Rc<dyn Fn(&str) -> bool>>,
    /// `Some(false)` leaves the gate shut so queue-before-ready can be asserted.
    pub open_gate: Option<bool>,
    /// Reuse a launch-config store, to assert what survives a host restart.
    pub launch_configs: Option<Rc<MemoryLaunchConfigStore>>,
    /// The production thread-index interface (design 2026-09-23, C).
    pub index: Option<Rc<dyn ThreadIndex>>,
    /// Told on every host-initiated interrupt (session tools, design 2026-10-14 §1.1).
    pub on_turn_interrupt: Option<Rc<dyn Fn(&str)>>,
    /// Unified MCP §9.3: the session-tool list moved and needs a restart at the next idle point.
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
    /// Host updates (spec 2026-11-01 P2.3): the threads this host owns, and whether it retires.
    pub ownership: Option<Rc<ThreadOwnership>>,
    /// Host updates (P2.3 R19): told of every release.
    pub on_thread_released: Option<Rc<dyn Fn(&str) -> Result<()>>>,
    /// Host updates (P2.3 R17): what an adoption stops of the previous owner's processes.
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
    /// §6.1 create-time resume, for the E5/E6 paths.
    pub resume: Option<HostThreadResume>,
    pub launch_env: Option<IndexMap<String, String>>,
    pub unset_env: Option<Vec<String>>,
    pub home_path: Option<String>,
    pub server_pool: Option<HostThreadServerPool>,
    pub profile: Option<HostThreadProfile>,
}

/// The harness's snapshot registry: holds what a test [`set`](Self::set)s and probes nothing.
#[derive(Default)]
pub struct StubSnapshotRegistry {
    /// Replaces `apply_usage_limits`, which does nothing by itself.
    pub on_usage_limits: Override<dyn Fn(AgentAdapterId, &RuntimeEvent)>,
    /// `apply_auth_status`, which this registry does not have by itself.
    pub on_auth_status: Override<dyn Fn(AgentAdapterId, &RuntimeEvent)>,
}
impl StubSnapshotRegistry {
    /// The adapter's snapshot from now on. Tells no listener.
    pub fn set(&self, _snapshot: ProviderSnapshot) {
        todo!()
    }
}
impl ProviderSnapshotRegistry for StubSnapshotRegistry {
    fn all(&self) -> Vec<Rc<ProviderSnapshot>> {
        todo!()
    }
    fn get(&self, _adapter_id: AgentAdapterId) -> Option<Rc<ProviderSnapshot>> {
        todo!()
    }
    fn refresh(&self, _adapter_id: AgentAdapterId, _input: ProviderRefreshInput) -> Promise<Result<Rc<ProviderSnapshot>>> {
        todo!()
    }
    fn ensure_workspace_snapshot(&self, _adapter_id: AgentAdapterId, _cwd: &str) {}
    fn apply_usage_limits(&self, adapter_id: AgentAdapterId, event: &RuntimeEvent) {
        if let Some(replacement) = self.on_usage_limits.get() {
            replacement(adapter_id, event);
        }
    }
    fn on_change(&self, _listener: Rc<dyn Fn(AgentAdapterId)>) -> Subscription {
        todo!()
    }
}
impl HostProviderSnapshotRegistry for StubSnapshotRegistry {
    fn apply_auth_status(&self, adapter_id: AgentAdapterId, event: &RuntimeEvent) {
        if let Some(added) = self.on_auth_status.get() {
            added(adapter_id, event);
        }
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
    pub async fn create_thread(&self, _input: TestThreadInput) -> Result<String> {
        todo!()
    }
    /// The orchestrator's drain.
    pub async fn settle(&self) -> Result<()> {
        self.orchestrator.drain().await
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
pub fn create_test_host(_options: TestHostOptions) -> TestHost {
    todo!()
}

/// A host on `store`: the real one (`create_thread_store`), or a test's own.
pub fn create_test_host_on(_store: Rc<dyn HostThreadStore>, _options: TestHostOptions) -> TestHost<dyn HostThreadStore> {
    todo!()
}
