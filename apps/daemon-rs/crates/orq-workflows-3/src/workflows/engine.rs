//! Port of apps/daemon/src/workflows/engine.ts
//!
//! The run engine (docs/superpowers/specs/2026-09-28-automated-workflows-design.md §3.4, §5.8–§5.11, §7.6).
//!
//! One engine per daemon. It owns the run queue (overlap policy per workflow, a global cap on concurrent runs, FIFO), the graph walk (dead-path
//! readiness, independent branches concurrently, agent blocks and sandbox processes behind their own global caps), block attempts and retries,
//! persistence (`run.json` on every state change, coalesced so the last state is never lost), resume after a restart, redaction of everything
//! persisted or broadcast, the throttled run events, and sub-workflows.
//!
//! Rules that hold throughout:
//! - Everything a block produces is redacted with the run's secrets BEFORE it is kept, persisted or published: downstream blocks read the
//!   redacted value too, so what they see is what a resumed run would read back from disk.
//! - A block persists what it waits on (`set_waiting_on`) before its side effect, and that call returns only once the state is on disk.
//! - `stop()` is fast and kills nothing: detached sandbox children, agent sessions and child runs carry on; the next engine resumes them from
//!   `run.json`. After `stop()` nothing more is written or published by this instance, whatever its executors still report.
//!
//! In this port:
//! - The engine is one `Rc<WorkflowRuntimeEngine>` that knows itself weakly (`me`): what outlives a call (a timer, a spawned block, a store
//!   listener) upgrades it. Its trait methods are lazy like every `async fn`: a call TS does not await at once goes through `rt::spawn`.
//! - A run in memory is an `Rc<ActiveRun>` whose fields are cells of their own; none is borrowed across a wait or a call out of this module.
//! - TS tells a stale execution by the identity of its block object (`a.run.blocks[id] !== block`). A block here is a value inside the record,
//!   so an execution remembers its block's [`ActiveRun::generations`] entry, which every loop reset of that block raises (`pass` would not do: a
//!   block reset while queued for a slot keeps its pass).
use super::scheduler_queue::{SlotPool, SlotRelease, create_slot_pool};
use async_trait::async_trait;
use indexmap::{IndexMap, IndexSet};
use orq_api_5::api_pkg::{
    AccountSelectionDecision, AgentChainEntry, DecideWorkflowGateRequest, DecideWorkflowGateResponse, ListWorkflowGatesQuery,
    ListWorkflowGatesResponse, ListWorkflowRunsResponse, ReportWorkflowStepResponse, RunWorkflowRequest, RunWorkflowResponse, StepReportArgs,
    Workflow, WorkflowNode, WorkflowNodeType, WorkflowRun, WorkflowRunErrorKind, WorkflowRunSkipReason, WorkflowRunStatus, WorkflowSummary,
    WorkflowsEventType,
};
use orq_api_agent_chat_13::api_pkg::agent_chat::CallerPrincipal;
use orq_mcp_7::workflows::agent::preview::AccountPreview;
use orq_root_3::workflows::sandbox::redact::SecretRedactor;
use orq_workflows_1::workflows::contracts::{
    AccountsReader, ChatClient, Clock, ClockTimer, CooldownStore, EnabledTrigger, EngineServices, FireRequest, GateServices, ListRunsOptions,
    LogStream, MintId, NodeExecutorRegistry, NodeOutput, PersistedRun, ProjectContext, ProjectOps, PromptRenderer, RunCaller, RunChildRequest,
    RunStore, SandboxRunner, SecretResolver, StartedChildRun, TriggerHost, UsageReader, WorkflowEngine, WorkflowLogger, WorkflowNotifier,
    WorkflowStore,
};
use orq_workflows_2::workflows::run_context::{DEFAULT_ENGINE_LIMITS, EngineStoppedError};
use orq_workflows_gates_1::workflows::gates::host::{GateHost, GateHostDeps, GateRunAccess, create_gate_host};
use orq_workflows_gates_1::workflows::gates::parking::{Parking, ParkingDeps, ParkingRun, create_parking};
use rt::abort::{AbortController, AbortSignal};
use rt::events::Subscription;
use rt::{Deferred, Promise, Result};
use serde_json::Value;
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

/// What a finished run resolves its waiters with: the contract's [`FinishedRun`](orq_workflows_1::workflows::contracts::FinishedRun).
pub use orq_workflows_1::workflows::contracts::FinishedRun as RunResult;

/// The services an executor gets, minus what the engine provides itself (`run_child`, `await_run`, `gates`, the clock, the ids, the logger and
/// the store).
#[derive(Clone)]
pub struct EngineServiceDeps {
    pub chat: Rc<dyn ChatClient>,
    pub usage: Rc<dyn UsageReader>,
    pub accounts: Rc<dyn AccountsReader>,
    pub cooldowns: Rc<dyn CooldownStore>,
    pub sandbox: Rc<dyn SandboxRunner>,
    pub projects: Rc<dyn ProjectOps>,
    pub prompts: Rc<dyn PromptRenderer>,
}

/// `publish(type, payload)`: broadcasts on WORKFLOWS_CHANNEL.
pub type PublishWorkflowEvent = Rc<dyn Fn(WorkflowsEventType, Value)>;
/// `summarize(workflow)`. A failure is logged (no `workflow.upserted` goes out) or reaches the caller of [`WorkflowEngine::summarize`].
pub type SummarizeWorkflow = Rc<dyn Fn(&Rc<Workflow>) -> Result<WorkflowSummary>>;

/// What [`create_workflow_engine`] runs on.
#[derive(Clone)]
pub struct WorkflowEngineOptions {
    pub store: Rc<dyn WorkflowStore>,
    pub run_store: Rc<dyn RunStore>,
    pub secrets: Rc<dyn SecretResolver>,
    pub executors: NodeExecutorRegistry,
    pub services: EngineServiceDeps,
    /// The WORKFLOWS_CHANNEL broadcaster.
    pub publish: PublishWorkflowEvent,
    pub notifier: Option<Rc<dyn WorkflowNotifier>>,
    /// The rail's summary row of a workflow (storage builds it from the run store's index): a builder, never a delegate back to the engine.
    pub summarize: SummarizeWorkflow,
    /// Without it the preview chooses nobody and says so.
    pub account_preview: Option<AccountPreview>,
    pub clock: Rc<dyn Clock>,
    pub mint_id: MintId,
    pub logger: Rc<dyn WorkflowLogger>,
}

// Internal state

/// Why and how a run ends early.
#[derive(Clone, Debug)]
struct Ending {
    /// Failed, cancelled, stopped or interrupted.
    status: WorkflowRunStatus,
    error: Option<String>,
    /// A structured reason for the run's error (additive; blocks carry their own).
    error_kind: Option<WorkflowRunErrorKind>,
    final_output_node_id: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RunPhase {
    Queued,
    Preparing,
    Walking,
}

/// A run this engine holds.
struct ActiveRun {
    run: RefCell<PersistedRun>,
    def: Rc<Workflow>,
    /// The executable nodes.
    nodes: IndexMap<String, Rc<WorkflowNode>>,
    /// Executable node ids in topological order.
    order: Vec<String>,
    /// Whole (redacted) outputs by node id; the record's block `output` may be only a preview.
    outputs: RefCell<IndexMap<String, Value>>,
    /// The secrets this run's expressions read (its own workflow's).
    secrets: Rc<IndexMap<String, String>>,
    /// What it redacts: its own secrets plus every ancestor run's (a parent may hand one down).
    redact_secrets: RefCell<Rc<IndexMap<String, String>>>,
    redactor: RefCell<Rc<dyn SecretRedactor>>,
    /// Aborted when the run ends early (failure, cancel, stop, timeout): every block's signal follows.
    abort: AbortController,
    /// Aborted when the run finalizes or the engine stops: the run's own timers.
    lifetime: AbortController,
    slots: RefCell<IndexMap<String, SlotRelease>>,
    in_flight: RefCell<IndexSet<String>>,
    /// Loops: how often a loop reset replaced each block (absent: never). An execution whose number is no longer the current one is stale.
    generations: RefCell<IndexMap<String, u64>>,
    /// Loops: each executing block's own abort, so a loop reset can stop just that block.
    block_aborts: RefCell<IndexMap<String, Rc<AbortController>>>,
    /// Blocks started regardless of readiness (the fired triggers, a test's first block, trigger-less roots).
    forced: RefCell<IndexSet<String>>,
    /// Trigger-less manual runs: what their root blocks read as `input`.
    root_input: RefCell<Option<Value>>,
    project: RefCell<Option<ProjectContext>>,
    phase: Cell<RunPhase>,
    ending: RefCell<Option<Ending>>,
    /// `finalize` has begun: nothing else changes the run.
    finished: Cell<bool>,
    waiters: RefCell<Vec<Deferred<RunResult>>>,
    dirty: RefCell<IndexSet<String>>,
    summary_dirty: Cell<bool>,
    edges_dirty: Cell<bool>,
    /// Loops: the loop counters changed since the last event.
    loops_dirty: Cell<bool>,
    /// `None`: never.
    last_publish_at: Cell<Option<i64>>,
    publish_timer: RefCell<Option<ClockTimer>>,
    publish_queued: Cell<bool>,
    saving: RefCell<Option<Promise<()>>>,
    save_requested: Cell<bool>,
    /// The workflow was deleted: its run directory is going away, never write it again.
    no_persist: Cell<bool>,
    children: RefCell<IndexSet<String>>,
    /// Ending grace backstop armed.
    grace_armed: Cell<bool>,
    /// gates: gate ids changed since the last `workflowRun.updated` (whole states ride it).
    gates_dirty: RefCell<IndexSet<String>>,
    /// gates: parked, its next work waiting for the run cap (gates/parking.rs).
    held: Cell<bool>,
}
impl ParkingRun for ActiveRun {
    fn run(&self) -> &RefCell<PersistedRun> {
        &self.run
    }
    fn in_flight(&self) -> Vec<String> {
        self.in_flight.borrow().iter().cloned().collect()
    }
    fn held(&self) -> bool {
        self.held.get()
    }
    fn set_held(&self, held: bool) {
        self.held.set(held)
    }
}

/// The run engine: the routes' [`WorkflowEngine`] and the triggers' [`TriggerHost`].
pub struct WorkflowRuntimeEngine {
    me: Weak<Self>,
    opts: WorkflowEngineOptions,
    agent_slots: Rc<SlotPool>,
    process_slots: Rc<SlotPool>,
    active: RefCell<IndexMap<String, Rc<ActiveRun>>>,
    /// Runs past the overlap decision whose record is being created: counted, never started.
    reserving: RefCell<IndexMap<String, Rc<ActiveRun>>>,
    stopped: Cell<bool>,
    stopping: Cell<bool>,
    summarizing: Cell<bool>,
    pump_queued: Cell<bool>,
    gate_host: Rc<GateHost>,
    parking: Rc<Parking<ActiveRun>>,
    /// What every executor is given.
    services: Rc<EngineServices>,
    /// The store's listeners, until `stop()`.
    subscriptions: RefCell<Vec<Subscription>>,
}

/// The engine over `opts`: it runs nothing before [`WorkflowEngine::resume`] and [`WorkflowEngine::start`], or a run is asked for.
pub fn create_workflow_engine(opts: WorkflowEngineOptions) -> Rc<WorkflowRuntimeEngine> {
    let engine = Rc::new_cyclic(|me: &Weak<WorkflowRuntimeEngine>| {
        let link = Rc::new(EngineLink {
            engine: me.clone(),
            clock: opts.clock.clone(),
            mint_id: opts.mint_id.clone(),
            logger: opts.logger.clone(),
            notifier: opts.notifier.clone(),
        });
        let gate_host = create_gate_host(link.clone());
        let (children, awaited) = (me.clone(), me.clone());
        let services = Rc::new(EngineServices {
            clock: opts.clock.clone(),
            mint_id: opts.mint_id.clone(),
            chat: opts.services.chat.clone(),
            usage: opts.services.usage.clone(),
            accounts: opts.services.accounts.clone(),
            cooldowns: opts.services.cooldowns.clone(),
            sandbox: opts.services.sandbox.clone(),
            projects: opts.services.projects.clone(),
            prompts: opts.services.prompts.clone(),
            store: opts.store.clone(),
            run_child: Rc::new(move |request| {
                let engine = children.upgrade();
                Box::pin(async move { engine.ok_or(EngineStoppedError)?.run_child(request).await })
            }),
            await_run: Rc::new(move |run_id, signal| {
                let engine = awaited.upgrade();
                Box::pin(async move { engine.ok_or(EngineStoppedError)?.await_run(&run_id, &signal).await })
            }),
            gates: Some(gate_host.clone() as Rc<dyn GateServices>),
            logger: opts.logger.clone(),
        });
        WorkflowRuntimeEngine {
            me: me.clone(),
            agent_slots: create_slot_pool(DEFAULT_ENGINE_LIMITS.max_concurrent_agent_blocks),
            process_slots: create_slot_pool(DEFAULT_ENGINE_LIMITS.max_concurrent_processes),
            active: RefCell::default(),
            reserving: RefCell::default(),
            stopped: Cell::new(false),
            stopping: Cell::new(false),
            summarizing: Cell::new(false),
            pump_queued: Cell::new(false),
            gate_host,
            parking: create_parking(link),
            services,
            subscriptions: RefCell::default(),
            opts,
        }
    });
    let me = Rc::downgrade(&engine);
    let deleted = engine.opts.store.on_deleted(Rc::new(move |workflow_id| {
        if let Some(engine) = me.upgrade() {
            engine.workflow_deleted(workflow_id);
        }
    }));
    engine.subscriptions.borrow_mut().push(deleted);
    engine
}

impl WorkflowRuntimeEngine {
    /// Ids of the runs this engine holds (queued or running).
    pub fn active_run_ids(&self) -> Vec<String> {
        self.active.borrow().keys().cloned().collect()
    }

    /// The engine's gate records (spec 2026-11-10 §6). Engine-internal callers (a loop edge at its limit, §7.2) open a person-decided gate with
    /// `gates().open_person_gate(run_id, spec)` and wait for its decision with `gates().await_gate(run_id, gate_id, signal)` (also after a
    /// restart: the deadline is re-armed from the record).
    pub fn gates(&self) -> &Rc<GateHost> {
        &self.gate_host
    }

    /// [`EngineServices::run_child`].
    async fn run_child(self: Rc<Self>, input: RunChildRequest) -> Result<StartedChildRun> {
        todo!()
    }

    /// [`EngineServices::await_run`]: the run's end; `signal` cancels it.
    async fn await_run(self: Rc<Self>, run_id: &str, signal: &AbortSignal) -> Result<RunResult> {
        todo!()
    }

    /// A definition is gone: its runs are cancelled, and never written again.
    fn workflow_deleted(&self, workflow_id: &str) {
        todo!()
    }
}

#[async_trait(?Send)]
impl WorkflowEngine for WorkflowRuntimeEngine {
    async fn run(&self, workflow_id: &str, request: RunWorkflowRequest, caller: RunCaller) -> Result<RunWorkflowResponse> {
        todo!()
    }

    async fn decide_gate(
        &self,
        run_id: &str,
        gate_id: &str,
        request: DecideWorkflowGateRequest,
        principal: &CallerPrincipal,
    ) -> Result<DecideWorkflowGateResponse> {
        self.gate_host.decide_request(run_id, gate_id, request, principal).await
    }

    async fn list_gates(&self, query: ListWorkflowGatesQuery) -> Result<ListWorkflowGatesResponse> {
        self.gate_host.list(query).await
    }

    async fn test_node(&self, workflow_id: &str, node_id: &str) -> Result<RunWorkflowResponse> {
        todo!()
    }

    async fn cancel(&self, run_id: &str) -> Result<bool> {
        todo!()
    }

    async fn wait_for_run(&self, run_id: &str) -> Result<RunResult> {
        todo!()
    }

    async fn get_run(&self, run_id: &str) -> Result<Option<WorkflowRun>> {
        todo!()
    }

    async fn list_runs(&self, workflow_id: &str, opts: ListRunsOptions) -> Result<ListWorkflowRunsResponse> {
        self.opts.run_store.list_for_workflow(workflow_id, opts).await
    }

    async fn node_output(&self, run_id: &str, node_id: &str) -> Result<NodeOutput> {
        todo!()
    }

    async fn node_log_path(&self, run_id: &str, node_id: &str, stream: LogStream) -> Result<Option<String>> {
        todo!()
    }

    fn is_node_log_live(&self, run_id: &str, node_id: &str) -> bool {
        todo!()
    }

    async fn delete_temp_project(&self, run_id: &str) -> Result<bool> {
        todo!()
    }

    async fn report_step_result(&self, session_id: &str, report: StepReportArgs) -> Result<ReportWorkflowStepResponse> {
        todo!()
    }

    async fn account_preview(&self, chain: Vec<AgentChainEntry>, project_path: Option<&str>) -> Result<AccountSelectionDecision> {
        todo!()
    }

    /// Fails when the options' `summarize` calls back here.
    fn summarize(&self, workflow: &Rc<Workflow>) -> Result<WorkflowSummary> {
        todo!()
    }

    async fn resume(&self) -> Result<()> {
        todo!()
    }

    fn start(&self) {
        todo!()
    }

    async fn stop(&self) -> Result<()> {
        todo!()
    }
}

#[async_trait(?Send)]
impl TriggerHost for WorkflowRuntimeEngine {
    fn enabled_triggers(&self, r#type: WorkflowNodeType) -> Vec<EnabledTrigger> {
        todo!()
    }

    async fn fire(&self, request: FireRequest) -> Result<RunWorkflowResponse> {
        todo!()
    }

    async fn record_skipped(&self, request: FireRequest, reason: WorkflowRunSkipReason) -> Result<()> {
        todo!()
    }

    fn on_definitions_changed(&self, listener: Rc<dyn Fn()>) -> Subscription {
        todo!()
    }
}

/// The engine as its gate host and its parking see it: weakly, since it owns both. With the engine gone there are no runs.
struct EngineLink {
    engine: Weak<WorkflowRuntimeEngine>,
    clock: Rc<dyn Clock>,
    mint_id: MintId,
    logger: Rc<dyn WorkflowLogger>,
    notifier: Option<Rc<dyn WorkflowNotifier>>,
}

#[async_trait(?Send)]
impl GateHostDeps for EngineLink {
    fn clock(&self) -> Rc<dyn Clock> {
        self.clock.clone()
    }
    fn mint_id(&self) -> String {
        (self.mint_id)()
    }
    fn logger(&self) -> Rc<dyn WorkflowLogger> {
        self.logger.clone()
    }
    fn access(&self, run_id: &str) -> Option<Rc<dyn GateRunAccess>> {
        todo!()
    }
    fn active_runs(&self) -> Vec<Rc<dyn GateRunAccess>> {
        todo!()
    }
    async fn load_run(&self, run_id: &str) -> Result<Option<PersistedRun>> {
        todo!()
    }
    async fn retained_runs(&self) -> Result<Vec<PersistedRun>> {
        todo!()
    }
    fn notifier(&self) -> Option<Rc<dyn WorkflowNotifier>> {
        self.notifier.clone()
    }
    fn stopped(&self) -> bool {
        todo!()
    }
}

impl ParkingDeps<ActiveRun> for EngineLink {
    fn clock(&self) -> Rc<dyn Clock> {
        self.clock.clone()
    }
    fn logger(&self) -> Rc<dyn WorkflowLogger> {
        self.logger.clone()
    }
    fn max_concurrent_runs(&self) -> i64 {
        todo!()
    }
    fn get(&self, run_id: &str) -> Option<Rc<ActiveRun>> {
        todo!()
    }
    fn all(&self) -> Vec<Rc<ActiveRun>> {
        todo!()
    }
    fn node_type(&self, r: &Rc<ActiveRun>, node_id: &str) -> Option<WorkflowNodeType> {
        todo!()
    }
    fn walking(&self, r: &Rc<ActiveRun>) -> bool {
        todo!()
    }
    fn counts(&self, r: &Rc<ActiveRun>) -> bool {
        todo!()
    }
    fn timeout_minutes(&self, r: &Rc<ActiveRun>) -> Option<f64> {
        todo!()
    }
    fn lifetime(&self, r: &Rc<ActiveRun>) -> AbortSignal {
        todo!()
    }
    fn changed(&self, r: &Rc<ActiveRun>) {
        todo!()
    }
    fn on_timeout(&self, r: &Rc<ActiveRun>, minutes: f64) {
        todo!()
    }
    fn resume(&self, r: &Rc<ActiveRun>) {
        todo!()
    }
    fn wake(&self) {
        todo!()
    }
}
