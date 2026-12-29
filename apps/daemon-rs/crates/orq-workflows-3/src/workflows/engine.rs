//! Port of apps/daemon/src/workflows/engine.ts
//!
//! The run engine.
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
//!   so an execution holds an [`OwnedBlock`]: the run's block until a loop reset replaces it, then its own copy of the pass it was running.
//! - A JS `await` always lets the caller finish first, a Rust one only when it has to wait: [`turn`] stands where that matters.
use super::scheduler_queue::{AcquireOptions, SlotPool, SlotRelease, create_slot_pool};
use async_trait::async_trait;
use indexmap::{IndexMap, IndexSet};
use orq_api_5::api_pkg::{
    AccountSelectionDecision, AgentChainEntry, DecideWorkflowGateRequest, DecideWorkflowGateResponse, EdgeState, ExpressionContext,
    ExpressionNodeState, GitRepoRef, GitTriggerEventKind, ListWorkflowGatesQuery, ListWorkflowGatesResponse, ListWorkflowRunsResponse,
    ManualTriggerPayload, ReadinessState, RenderOptions, RenderResult, RenderValueOptions, RenderValueResult, ReportWorkflowStepResponse,
    RunWorkflowRequest, RunWorkflowResponse, StepReportArgs, SubWorkflowTriggerPayload, ValidateWorkflowInputOptions, ValidateWorkflowOptions,
    WORKFLOW_LIMITS, Workflow, WorkflowBlockError, WorkflowBlockErrorKind, WorkflowBlockPass, WorkflowBlockRun, WorkflowBlockStatus,
    WorkflowErrorCode, WorkflowGateDeciderKind, WorkflowGatePhase, WorkflowGateSource, WorkflowGateState, WorkflowInputError, WorkflowNode,
    WorkflowNodeType, WorkflowProblem, WorkflowProblemSeverity, WorkflowProject, WorkflowRun, WorkflowRunErrorKind, WorkflowRunProgress,
    WorkflowRunSkipReason, WorkflowRunStartedBy, WorkflowRunStatus, WorkflowRunSummary, WorkflowRunTempProject, WorkflowRunTrigger,
    WorkflowRunUpdatedPayload, WorkflowStepReport, WorkflowSummary, WorkflowTriggerKind, WorkflowTriggerPayload, WorkflowsEventType,
    check_step_report, compute_readiness, downstream_of, executable_nodes, is_gate_waiting, is_loop_edge, is_run_active, is_trigger_type,
    pass_through_handle, pinned_handle, render_template, render_template_value, report_required, step_report_decl, topological_order, upstream_of,
    validate_workflow, validate_workflow_input, workflow_input_errors_text, workflow_run_inputs,
};
use orq_api_agent_chat_13::api_pkg::agent_chat::CallerPrincipal;
use orq_config_3::config_pkg::workflows::{
    NO_LOOP_LIMIT, StopAs, SubWorkflowConfig, TriggerGitConfig, WORKFLOW_GRAPH_ID_PATTERN, WorkflowOverlap, WorkflowProjectSource,
};
use orq_mcp_7::workflows::agent::preview::AccountPreview;
use orq_root_3::workflows::sandbox::redact::{SecretRedactor, create_redactor};
use orq_workflows_1::workflows::contracts::{
    AccountsReader, AgentWait, ChatClient, ChildRunWait, Clock, ClockTimer, CooldownStore, CreateTempProject, EnabledTrigger, EngineServices,
    FireRequest, GateServices, GateWait, GateWaitDecider, GateWaitLoopLimit, ListRunsOptions, LiveInput, LogStream, MintId, NodeExecutionContext,
    NodeExecutionHost, NodeExecutorRegistry, NodeOutput, NodeResult, NodeRunPatch, PersistedBlockState, PersistedRun, ProjectContext, ProjectOps,
    PromptRenderer, QueuedFor, Redactor, RunCaller, RunChildRequest, RunStore, SandboxRunner, SecretResolver, StartedChildRun, TempProjectSource,
    TimerPurpose, TimerWait, TriggerHost, UnreadableConfig, UsageReader, WaitingOn, WorkflowEngine, WorkflowLogger, WorkflowNotifier, WorkflowStore, redact_as,
};
use orq_workflows_2::workflows::gates::state::{PERSON_LABEL, clip_chars, is_loop_limit_wait, person_deadline};
use orq_workflows_2::workflows::loops::limit::{
    LOOP_LIMIT_ALLOW, LOOP_LIMIT_CHOICES, LoopLimitEnd, LoopLimitFacts, LoopLimitInput, loop_limit_details, loop_limit_error, loop_limit_question,
};
use orq_workflows_2::workflows::loops::state::{
    LoopEdge, LoopResetInput, PendingInterruption, apply_loop_reset, latest_pass, loop_count, loop_edge_taken, loop_feedback_of, loop_limit,
    loop_namespace, node_loop_context, pending_interruptions, settle_interrupted_pass, storage_attempt,
};
use orq_workflows_2::workflows::run_context::{
    ChildRunUnknownError, DEFAULT_ENGINE_LIMITS, EngineStoppedError, WaitNotSavedError, WorkflowEngineError, add_parent_secrets,
    block_timeout_ms, filtered_secret_expressions, is_finished_block_status, json_text, max_tries_of, output_preview, own_redact_secrets,
    public_block, public_run, retry_delay_ms, sleep_until, to_run_summary,
};
// Gates, parked runs: their logic lives in gates/*; the hooks here are marked "gates:".
use orq_workflows_gates_1::workflows::gates::host::{
    GateHost, GateHostDeps, GateRunAccess, OpenPersonGateSpec, PersonGateResult, create_gate_host,
};
use orq_workflows_gates_1::workflows::gates::parking::{Parking, ParkingDeps, ParkingRun, create_parking};
use rt::abort::{AbortController, AbortSignal};
use rt::crypto::sha256_hex;
use rt::date::{self, Date};
use rt::events::Subscription;
use rt::json::{self, Map, Value};
use rt::{Deferred, Error, LocalBoxFuture, Promise, Result, num, path, sort, str16};
use serde_json::json;
use std::cell::{Cell, RefCell};
use std::collections::HashSet;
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
impl Ending {
    fn failed(error: impl Into<String>) -> Self {
        Self { status: WorkflowRunStatus::Failed, error: Some(error.into()), error_kind: None, final_output_node_id: None }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RunPhase {
    Queued,
    Preparing,
    Walking,
}

/// The block state one execution owns: the run's block, until a loop reset gives the run its next pass; from then on a private copy of the pass it
/// was running, which nothing else reads.
struct OwnedBlock {
    node: Rc<WorkflowNode>,
    archived: RefCell<Option<PersistedBlockState>>,
}
impl OwnedBlock {
    fn new(node: Rc<WorkflowNode>) -> Self {
        Self { node, archived: RefCell::new(None) }
    }
    /// The run's block is no longer this execution's. Only the first time counts.
    fn supersede(&self, archived: PersistedBlockState) {
        self.archived.borrow_mut().get_or_insert(archived);
    }
    fn superseded(&self) -> bool {
        self.archived.borrow().is_some()
    }
    /// `f` must not touch `a.run`.
    fn with<R>(&self, a: &ActiveRun, f: impl FnOnce(&mut PersistedBlockState) -> R) -> R {
        let noted = |block: &mut PersistedBlockState| {
            let answer = f(block);
            block.note_keys(&[]);
            answer
        };
        if let Some(block) = self.archived.borrow_mut().as_mut() {
            return noted(block);
        }
        noted(a.run.borrow_mut().blocks.entry(self.node.id.clone()).or_insert_with(|| new_block(&self.node)))
    }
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
    /// What it redacts: its own secrets and the texts its templates make of them, plus every ancestor run's (a parent may hand one down).
    redact_secrets: RefCell<Rc<IndexMap<String, String>>>,
    redactor: RefCell<Rc<dyn SecretRedactor>>,
    /// Aborted when the run ends early (failure, cancel, stop, timeout): every block's signal follows.
    abort: AbortController,
    /// Aborted when the run finalizes or the engine stops: the run's own timers.
    lifetime: AbortController,
    slots: RefCell<IndexMap<String, SlotRelease>>,
    in_flight: RefCell<IndexSet<String>>,
    /// Loops: what each executing block owns, so a loop reset can leave it the pass it runs.
    executions: RefCell<IndexMap<String, Rc<OwnedBlock>>>,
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
    saving: Cell<bool>,
    /// What the `save` calls the next write answers got.
    save_waiters: RefCell<Vec<Deferred<Option<String>>>>,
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

/// `trigger` and `payload` of a run, and what else it starts with.
struct RunSpec {
    trigger: WorkflowRunTrigger,
    payload: WorkflowTriggerPayload,
    test: bool,
    force: bool,
    depth: i64,
    parent_run_id: Option<String>,
    retry_of: Option<String>,
    /// Retry from the trigger: the source run's payload, everything re-run (no reused outputs).
    fresh_retry: bool,
    from_node_id: Option<String>,
    test_node_only: bool,
    use_pinned: bool,
    /// A child run: its top-level run's frozen sub-workflow definitions (`PersistedRun::sub_workflows`).
    sub_workflows: Option<IndexMap<String, Rc<Workflow>>>,
    /// A child run: its id, derived from its parent run, block and attempt ([`child_run_id_for`]).
    run_id: Option<String>,
    /// A child run: the attempt of the parent's block that started it.
    parent_attempt: Option<i64>,
    /// gates: who started the run (a child run carries its top-level run's).
    started_by: Option<WorkflowRunStartedBy>,
}
impl RunSpec {
    /// Not a test, not forced, top level; nothing optional.
    fn new(trigger: WorkflowRunTrigger, payload: WorkflowTriggerPayload) -> Self {
        Self {
            trigger,
            payload,
            test: false,
            force: false,
            depth: 0,
            parent_run_id: None,
            retry_of: None,
            fresh_retry: false,
            from_node_id: None,
            test_node_only: false,
            use_pinned: false,
            sub_workflows: None,
            run_id: None,
            parent_attempt: None,
            started_by: None,
        }
    }
    /// A trigger's fire.
    fn fired(request: FireRequest) -> Self {
        let trigger = WorkflowRunTrigger { kind: request.kind, node_id: request.trigger_node_id, text: request.text, ..Default::default() };
        Self { started_by: Some(WorkflowRunStartedBy::Trigger), ..Self::new(trigger, request.payload) }
    }
    /// The blocks a run from `from_node_id` executes.
    fn executed(&self, workflow: &Workflow, from_node_id: &str) -> IndexSet<String> {
        let mut executed = IndexSet::from([from_node_id.to_owned()]);
        if !self.test_node_only {
            executed.extend(downstream_of(workflow, from_node_id));
        }
        executed
    }
}

/// A run's record before any block has a state.
fn base_run(workflow: &Rc<Workflow>, run_id: &str, spec: &RunSpec, now: &str, redactor: &dyn SecretRedactor) -> PersistedRun {
    let summary = WorkflowRunSummary {
        id: run_id.to_owned(),
        workflow_id: workflow.id.clone(),
        workflow_name: workflow.name.clone(),
        status: WorkflowRunStatus::Queued,
        trigger: spec.trigger.clone(),
        test: spec.test,
        queued_at: now.to_owned(),
        parent_run_id: spec.parent_run_id.clone(),
        retry_of: spec.retry_of.clone(),
        ..Default::default()
    };
    PersistedRun {
        depth: spec.depth,
        from_node_id: spec.from_node_id.clone(),
        test_node_only: spec.test_node_only.then_some(true),
        use_pinned: spec.use_pinned.then_some(true),
        started_by: spec.started_by.clone(),
        ..PersistedRun::new(summary, workflow.clone(), Some(redact_payload(redactor, &spec.payload)))
    }
}

/// `redactor.value(payload)`. Its `kind` tag is this build's own word, never a secret's to blank.
fn redact_payload(redactor: &dyn SecretRedactor, payload: &WorkflowTriggerPayload) -> WorkflowTriggerPayload {
    let Value::Object(mut redacted) = redactor.value(json::to_value(payload)) else { return payload_of(payload.kind()) };
    redacted.insert("kind".into(), Value::String(payload.kind().as_str().to_owned()));
    json::from_value(Value::Object(redacted)).unwrap_or_else(|_| payload_of(payload.kind()))
}

/// An empty payload of that kind.
fn payload_of(kind: WorkflowTriggerKind) -> WorkflowTriggerPayload {
    match kind {
        WorkflowTriggerKind::Schedule => WorkflowTriggerPayload::Schedule(Default::default()),
        WorkflowTriggerKind::Git => WorkflowTriggerPayload::Git(Default::default()),
        WorkflowTriggerKind::Subworkflow => WorkflowTriggerPayload::Subworkflow(Default::default()),
        _ => WorkflowTriggerPayload::Manual(Default::default()),
    }
}

/// Why a stub did not run.
#[derive(Default)]
struct StubDetail {
    skip_reason: Option<WorkflowRunSkipReason>,
    error: Option<String>,
    skip_detail: Option<String>,
}

/// An output as the record keeps it, and whole. `None`: the block has none (JS `undefined`).
#[derive(Default)]
struct PreparedOutput {
    output: Option<Value>,
    output_truncated: bool,
    output_file: Option<String>,
    whole: Option<Value>,
}

/// A block's state a new run starts with.
struct Seed {
    prepared: PreparedOutput,
    status: WorkflowBlockStatus,
    attempt: i64,
    handle: Option<String>,
    error: Option<WorkflowBlockError>,
    started_at: Option<String>,
    ended_at: Option<String>,
    pinned: Option<bool>,
}
impl Seed {
    fn apply(self, a: &ActiveRun, block: &mut PersistedBlockState) {
        block.status = self.status;
        block.attempt = self.attempt;
        block.handle = self.handle;
        block.error = self.error;
        block.started_at = self.started_at;
        block.ended_at = self.ended_at;
        block.pinned = self.pinned;
        block.note_keys(&["handle", "error", "startedAt", "endedAt", "pinned"]);
        a.apply_output(block, self.prepared);
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum OverlapDecision {
    Start,
    Queue,
    Skip,
}

/// A loop edge a block finished on.
struct LoopTaken {
    /// Not taken: at its limit, the block waits on the person.
    at_limit: bool,
    /// The run event to record.
    event: Value,
}

/// Blocks whose re-execution after a restart has no side effect to repeat (or none before their `waiting_on`).
const SAFE_TO_RERUN: [WorkflowNodeType; 10] = [
    WorkflowNodeType::TriggerManual,
    WorkflowNodeType::TriggerSchedule,
    WorkflowNodeType::TriggerGit,
    WorkflowNodeType::If,
    WorkflowNodeType::Switch,
    WorkflowNodeType::Merge,
    WorkflowNodeType::Stop,
    WorkflowNodeType::Wait,
    WorkflowNodeType::Http,
    // gates: nothing happens before its WaitingOn (the record is saved with it).
    WorkflowNodeType::Gate,
];

/// The id of the child run one attempt of a Run workflow block starts: derived from (parent run, block, attempt), so the binding is exact and
/// durable: asking again finds that run, never another.
fn child_run_id_for(parent_run_id: &str, node_id: &str, attempt: i64) -> String {
    // UUID-shaped, hash first (as minted ids are): the 8-character prefixes temp-project names and the UI's short labels take keep their full
    // entropy.
    let h = sha256_hex(format!("{parent_run_id}\0{node_id}\0{attempt}"));
    let part = |from: usize, to: usize| h.get(from..to).unwrap_or_default();
    format!("{}-{}-{}-{}-{}", part(0, 8), part(8, 12), part(12, 16), part(16, 20), part(20, 32))
}

/// `report_step_result` from any chat that is not a reporting step's.
const NOT_A_REPORTING_STEP: &str = "This chat is not a workflow step that reports a result.";

/// False for failures a retry cannot fix: every account of the chain is burnt, a hard limit was hit, a loop edge reached its limit (a retry would
/// only take it again), a gate expired, or nobody can tell whether the attempt's child run exists.
fn is_retryable(error: &WorkflowBlockError) -> bool {
    if error.detail.as_ref().is_some_and(|detail| json::get_bool(detail, &["childRunUnknown"]) == Some(true)) {
        return false;
    }
    !matches!(
        error.kind,
        WorkflowBlockErrorKind::AllBurnt
            | WorkflowBlockErrorKind::LimitExceeded
            | WorkflowBlockErrorKind::LoopLimit
            | WorkflowBlockErrorKind::GateExpired
    )
}

/// A WaitingOn that means the block is WAITING (not working): a timer (Wait, retry delay), or an agent block waiting for a usage reset
/// (`phase: "waiting-reset"`, persisted as kind "agent"). A waiting block holds no global slot.
fn is_wait_state(waiting_on: &WaitingOn) -> bool {
    // gates: a gate's wait (either phase, its reviewer agent included) holds no slot.
    match waiting_on {
        WaitingOn::Agent(wait) => wait.phase == "waiting-reset",
        waiting_on => matches!(waiting_on.kind(), "timer" | "gate"),
    }
}

const MAX_BLOCK_WARNINGS: usize = 50;
const DAY_MS: f64 = 24.0 * 60.0 * 60_000.0;

fn refusal(status_code: i64, code: WorkflowErrorCode, message: impl Into<String>) -> Error {
    WorkflowEngineError::new(status_code, code, message).into()
}

/// INVALID_INPUT: every problem with a run's input against the declared inputs.
fn invalid_input(lead: &str, errors: Vec<WorkflowInputError>) -> Error {
    let message = format!("{lead}: {}.", workflow_input_errors_text(&errors, None));
    WorkflowEngineError { input_errors: Some(errors), ..WorkflowEngineError::new(400, WorkflowErrorCode::InvalidInput, message) }.into()
}

/// The errors that keep a definition from running.
fn validation_errors(workflow: &Workflow) -> Option<Vec<WorkflowProblem>> {
    let mut problems = validate_workflow(&json::to_value(workflow), &ValidateWorkflowOptions::default()).problems;
    problems.retain(|problem| problem.severity == WorkflowProblemSeverity::Error);
    Some(problems).filter(|problems| !problems.is_empty())
}

/// Refuses a definition with errors: "<lead> has errors: …".
fn valid(workflow: &Workflow, lead: &str) -> Result<()> {
    let Some(problems) = validation_errors(workflow) else { return Ok(()) };
    let message = format!("{lead} has errors: {}", first_message(&problems));
    Err(WorkflowEngineError { problems: Some(problems), ..WorkflowEngineError::new(400, WorkflowErrorCode::InvalidWorkflow, message) }.into())
}

fn first_message(problems: &[WorkflowProblem]) -> &str {
    problems.first().map_or("", |problem| &problem.message)
}

fn internal_error(message: impl Into<String>) -> WorkflowBlockError {
    WorkflowBlockError::new(WorkflowBlockErrorKind::Internal, message)
}

fn slugify(name: &str) -> String {
    let mut slug = String::new();
    for c in name.to_lowercase().chars() {
        if c.is_ascii_lowercase() || c.is_ascii_digit() {
            slug.push(c);
        } else if !slug.ends_with('-') {
            slug.push('-');
        }
    }
    let slug = slug.trim_matches('-');
    let slug = slug.get(..24).unwrap_or(slug).trim_end_matches('-');
    if slug.is_empty() { "run".into() } else { slug.into() }
}

fn iso(date: Date) -> String {
    date.to_iso_string().unwrap_or_default()
}

/// A block that has not run.
fn new_block(node: &WorkflowNode) -> PersistedBlockState {
    WorkflowBlockRun::new(&node.id, &node.name, node.node_type(), WorkflowBlockStatus::Pending).into()
}

/// An archived pass as the block of its own that a stopped execution resumes.
fn archived_state(node: &WorkflowNode, pass: WorkflowBlockPass, waiting_on: WaitingOn) -> PersistedBlockState {
    let block = WorkflowBlockRun {
        attempt: pass.attempt,
        queued_at: pass.queued_at,
        started_at: pass.started_at,
        ended_at: pass.ended_at,
        output: pass.output,
        output_truncated: pass.output_truncated,
        handle: pass.handle,
        error: pass.error,
        warnings: pass.warnings,
        selection: pass.selection,
        hops: pass.hops,
        session_id: pass.session_id,
        activity: pass.activity,
        logs: pass.logs,
        waiting_until: pass.waiting_until,
        child_run_id: pass.child_run_id,
        pinned: pass.pinned,
        report: pass.report,
        gate_id: pass.gate_id,
        pass: Some(pass.pass),
        loop_feedback: pass.loop_feedback,
        session_note: pass.session_note,
        extra: pass.extra,
        origin: pass.origin,
        ..WorkflowBlockRun::new(&node.id, &node.name, node.node_type(), WorkflowBlockStatus::Running)
    };
    PersistedBlockState { waiting_on: Some(waiting_on), pass_attempt_base: Some(0), ..block.into() }
}

fn clear_wait(block: &mut PersistedBlockState) {
    block.waiting_on = None;
    block.waiting_until = None;
    block.drop_key("waitingUntil");
}

fn succeeded_or_failed(status: WorkflowBlockStatus) -> bool {
    matches!(status, WorkflowBlockStatus::Succeeded | WorkflowBlockStatus::Failed)
}

/// The workflow ids a definition's Run workflow blocks name.
fn child_ids(definition: &Workflow) -> Vec<String> {
    definition.nodes.iter().filter_map(|node| Some(node.config_of::<SubWorkflowConfig>()?.workflow_id.clone())).collect()
}

/// The part of a frozen map a child run of `root_id` needs: the workflows ITS blocks reach, recursively, never its parent's whole map (each
/// run.json holds only its own subtree).
fn subtree_of(root_id: &str, frozen: &IndexMap<String, Rc<Workflow>>) -> IndexMap<String, Rc<Workflow>> {
    let mut out = IndexMap::new();
    let mut frontier = frozen.get(root_id).map(|root| child_ids(root)).unwrap_or_default();
    while !frontier.is_empty() {
        for id in std::mem::take(&mut frontier) {
            if id == root_id || out.contains_key(&id) {
                continue;
            }
            let Some(definition) = frozen.get(&id) else { continue };
            frontier.extend(child_ids(definition));
            out.insert(id, definition.clone());
        }
    }
    out
}

/// What a JS `await` does even when what it awaits has settled: the caller's synchronous work ends first. Rust goes straight on, so this stands
/// wherever a started future must not act within the call that started it.
async fn turn() {
    rt::promise::after_microtasks(1).await
}

/// Writes `a`'s record until no `save` call waits for it.
async fn write_run(run_store: Rc<dyn RunStore>, logger: Rc<dyn WorkflowLogger>, a: Rc<ActiveRun>) {
    // The first write also answers the calls made with this one.
    turn().await;
    loop {
        let waiters = a.save_waiters.take();
        if waiters.is_empty() {
            break;
        }
        let mut failed = None;
        if !a.no_persist.get() {
            let snapshot = a.run.borrow().clone();
            failed = run_store.save(&snapshot).await.err().map(|error| error.message().to_owned());
            if let Some(error) = &failed {
                logger.error("workflow run save failed", json!({ "runId": snapshot.id, "error": error }));
            }
        }
        // A failed write leaves its callers to the next one, which holds their changes too.
        if failed.is_some() && !a.save_waiters.borrow().is_empty() {
            a.save_waiters.borrow_mut().splice(..0, waiters);
        } else {
            for waiter in waiters {
                waiter.resolve(failed.clone());
            }
        }
    }
    a.saving.set(false);
}

impl ActiveRun {
    /// See [`NodeExecutionHost::own_redact_secrets`].
    fn own_redact_secrets(&self) -> IndexMap<String, String> {
        own_redact_secrets(&self.def, &self.secrets, self.run.borrow().secret_expressions.as_deref())
    }
    /// Redacts what the filters of `template` make of the run's secrets too; false when it adds none. The run's next save, before the text
    /// is sent, records it.
    fn redact_template(&self, template: &str) -> bool {
        {
            let mut run = self.run.borrow_mut();
            let known = run.secret_expressions.clone().unwrap_or_default();
            let all: IndexSet<String> = known.iter().cloned().chain(filtered_secret_expressions(template)).collect();
            if all.len() == known.len() {
                return false;
            }
            run.secret_expressions = Some(all.into_iter().collect());
        }
        let mut union = self.own_redact_secrets();
        add_parent_secrets(&mut union, &self.redact_secrets.borrow());
        self.redactor.replace(create_redactor(&union));
        self.redact_secrets.replace(Rc::new(union));
        true
    }

    fn new(run: PersistedRun, secrets: IndexMap<String, String>, redact_secrets: IndexMap<String, String>) -> Self {
        let def = run.definition.clone();
        let nodes: IndexMap<String, Rc<WorkflowNode>> =
            executable_nodes(&*def).into_iter().map(|node| (node.id.clone(), Rc::new(node.clone()))).collect();
        let order = topological_order(&*def).unwrap_or_else(|| executable_nodes(&*def).into_iter().map(|node| node.id.clone()).collect());
        Self {
            run: RefCell::new(run),
            def,
            nodes,
            order,
            outputs: RefCell::default(),
            secrets: Rc::new(secrets),
            redactor: RefCell::new(create_redactor(&redact_secrets)),
            redact_secrets: RefCell::new(Rc::new(redact_secrets)),
            abort: AbortController::new(),
            lifetime: AbortController::new(),
            slots: RefCell::default(),
            in_flight: RefCell::default(),
            executions: RefCell::default(),
            block_aborts: RefCell::default(),
            forced: RefCell::default(),
            root_input: RefCell::default(),
            project: RefCell::default(),
            phase: Cell::new(RunPhase::Queued),
            ending: RefCell::default(),
            finished: Cell::new(false),
            waiters: RefCell::default(),
            dirty: RefCell::default(),
            summary_dirty: Cell::new(false),
            edges_dirty: Cell::new(false),
            loops_dirty: Cell::new(false),
            last_publish_at: Cell::new(None),
            publish_timer: RefCell::default(),
            publish_queued: Cell::new(false),
            saving: Cell::new(false),
            save_waiters: RefCell::default(),
            no_persist: Cell::new(false),
            children: RefCell::default(),
            grace_armed: Cell::new(false),
            gates_dirty: RefCell::default(),
            held: Cell::new(false),
        }
    }

    fn id(&self) -> String {
        self.run.borrow().id.clone()
    }

    fn parent_run_id(&self) -> Option<String> {
        self.run.borrow().parent_run_id.clone()
    }

    fn redactor(&self) -> Rc<dyn SecretRedactor> {
        self.redactor.borrow().clone()
    }

    fn redact_error(&self, error: &WorkflowBlockError) -> WorkflowBlockError {
        let redactor = self.redactor();
        redact_as(&*redactor, error).unwrap_or_else(|_| WorkflowBlockError::new(error.kind.clone(), redactor.text(&error.message)))
    }

    /// A top-level run the global cap counts: started, not finished, not parked.
    fn counts_toward_cap(&self) -> bool {
        let run = self.run.borrow();
        run.depth == 0 && self.phase.get() != RunPhase::Queued && !self.finished.get() && run.parked != Some(true)
    }

    fn release_slots(&self) {
        for (_, release) in self.slots.take() {
            release();
        }
    }

    fn block_status(&self, node_id: &str) -> Option<WorkflowBlockStatus> {
        self.run.borrow().blocks.get(node_id).map(|block| block.status)
    }

    /// Changes the run's block; nothing when it has none. `f` must not touch `run`.
    fn with_block(&self, node_id: &str, f: impl FnOnce(&mut PersistedBlockState)) {
        if let Some(block) = self.run.borrow_mut().blocks.get_mut(node_id) {
            f(block);
            block.note_keys(&[]);
        }
    }

    fn with_temp_project(&self, f: impl FnOnce(&mut WorkflowRunTempProject)) {
        if let Some(temp) = &mut self.run.borrow_mut().temp_project {
            f(temp);
        }
    }

    fn settle_interrupted(&self, node_id: &str) -> bool {
        settle_interrupted_pass(self.run.borrow_mut().blocks.get_mut(node_id))
    }

    // Outputs

    fn apply_output(&self, block: &mut PersistedBlockState, prepared: PreparedOutput) {
        // Deleted before they are set, as in TS: an output of an earlier attempt does not hold their place.
        (block.output, block.output_truncated, block.output_file) = (None, None, None);
        block.note_keys(&[]);
        block.output = prepared.output;
        block.output_truncated = prepared.output_truncated.then_some(true);
        block.output_file = prepared.output_file;
        block.note_keys(&[]);
        let mut outputs = self.outputs.borrow_mut();
        match prepared.whole {
            Some(whole) => outputs.insert(block.node_id.clone(), whole),
            None => outputs.shift_remove(&block.node_id),
        };
    }

    fn add_warnings(&self, owned: &OwnedBlock, warnings: &[String]) {
        if warnings.is_empty() {
            return;
        }
        let redactor = self.redactor();
        owned.with(self, |block| {
            let held = block.warnings.as_ref().map_or(0, Vec::len);
            let mut merged: IndexSet<String> = block.warnings.iter().flatten().cloned().collect();
            for warning in warnings {
                if merged.len() >= MAX_BLOCK_WARNINGS {
                    break;
                }
                if !warning.is_empty() {
                    merged.insert(redactor.text(warning));
                }
            }
            if merged.len() != held {
                block.warnings = Some(merged.into_iter().collect());
            }
        })
    }

    // The run context an expression reads

    fn live_inputs_of(&self, node_id: &str) -> Vec<LiveInput> {
        let run = self.run.borrow();
        let outputs = self.outputs.borrow();
        let mut out: Vec<LiveInput> = Vec::new();
        for edge in &self.def.edges {
            // Loops: a loop edge is never an input (its target reads its forward inputs on every pass).
            if edge.target != node_id || out.iter().any(|input| input.node_id == edge.source) || is_loop_edge(edge) {
                continue;
            }
            let Some(block) = run.blocks.get(&edge.source) else { continue };
            let default_handle = match block.status {
                WorkflowBlockStatus::Succeeded => "success",
                WorkflowBlockStatus::Failed => "error",
                _ => continue,
            };
            if block.handle.as_deref().unwrap_or(default_handle) != edge.source_handle {
                continue;
            }
            out.push(LiveInput {
                node_id: edge.source.clone(),
                name: block.name.clone(),
                output: outputs.get(&edge.source).or(block.output.as_ref()).cloned(),
            });
        }
        out
    }

    fn input_of(&self, node_id: &str) -> Option<Value> {
        let mut live = self.live_inputs_of(node_id);
        match live.len() {
            0 => self.root_input.borrow().clone().filter(|_| self.forced.borrow().contains(node_id)),
            1 => live.pop().and_then(|input| input.output),
            _ => {
                let named = live.into_iter().filter_map(|input| Some((input.name, input.output?)));
                Some(Value::Object(named.collect()))
            }
        }
    }

    fn trigger_value(&self) -> Option<Value> {
        self.run.borrow().trigger_payload.as_ref().map(json::to_value)
    }

    /// Every root but `secrets`.
    fn expression_context(&self, node_id: &str, attempt: i64, branch: Option<&str>) -> ExpressionContext {
        let input = self.input_of(node_id);
        let trigger = self.trigger_value();
        let run = self.run.borrow();
        let outputs = self.outputs.borrow();
        let mut nodes = IndexMap::new();
        for (id, block) in &run.blocks {
            // Loops: a block a loop reset reads as its latest finished pass until its new one finishes.
            let (status, output, error) = if is_finished_block_status(block.status) {
                (block.status, &block.output, &block.error)
            } else {
                match latest_pass(block).filter(|pass| is_finished_block_status(pass.status)) {
                    Some(pass) => (pass.status, &pass.output, &pass.error),
                    None => continue,
                }
            };
            let state = ExpressionNodeState {
                output: outputs.get(id).or(output.as_ref()).cloned(),
                status: status.as_str().to_owned(),
                error: error.as_ref().map(json::to_value),
            };
            nodes.insert(block.name.clone(), state);
        }
        let project = self.project.borrow();
        let project_path = project.as_ref().map(|project| &project.path).or(run.project_path.as_ref());
        let mut project_view = json!({
            "path": project_path.cloned().unwrap_or_default(),
            "name": project.as_ref().map(|project| project.name.clone()).unwrap_or_default(),
            "workspace": project.as_ref().map(|project| project.workspace.clone()).unwrap_or_default(),
        });
        if let (Some(view), Some(branch)) = (project_view.as_object_mut(), branch) {
            view.insert("branch".into(), branch.into());
        }
        ExpressionContext {
            nodes,
            input,
            trigger,
            run: Some(json!({
                "id": run.id,
                "startedAt": run.started_at.as_ref().unwrap_or(&run.queued_at),
                "workflowId": run.workflow_id,
                "workflowName": run.workflow_name,
                "attempt": attempt,
            })),
            project: Some(project_view),
            secrets: IndexMap::new(),
            workflow: Some(json!({ "id": self.def.id, "name": self.def.name })),
            // Loops: `{{ loop.pass }}` / `{{ loop.feedback }}` of this block.
            r#loop: Some(loop_namespace(run.blocks.get(node_id).map(|block| &block.block))),
        }
    }

    /// A test run's pinned output for `node`, and the handle it takes (an agent with outcomes: the pin's `outcome`).
    fn pin_for(&self, node: &WorkflowNode) -> Option<(Value, String)> {
        let run = self.run.borrow();
        if run.use_pinned != Some(true) || run.from_node_id.as_ref() == Some(&node.id) {
            return None;
        }
        let value = self.def.pinned.as_ref()?.get(&node.id)?;
        Some((value.clone(), pinned_handle(node, value)?))
    }

    fn has_error_edge(&self, node_id: &str) -> bool {
        self.def.edges.iter().any(|edge| edge.source == node_id && edge.source_handle == "error" && self.nodes.contains_key(&edge.target))
    }

    // The walk

    /// Loops: a forced block (a fired trigger, a run's first block, a trigger-less root) starts regardless of readiness on its first pass, and
    /// again only as a loop's target: a later pass of a block downstream of the target waits for its inputs like any other.
    fn forced_this_pass(&self, node_id: &str) -> bool {
        let run = self.run.borrow();
        let Some(block) = run.blocks.get(node_id).filter(|block| block.pass.unwrap_or(1) != 1) else { return true };
        let Some(loop_edge_id) = &block.loop_edge_id else { return true };
        self.def.edges.iter().any(|edge| edge.id == *loop_edge_id && edge.target == node_id)
    }

    fn is_pending(&self, node_id: &str) -> bool {
        self.block_status(node_id) == Some(WorkflowBlockStatus::Pending) && !self.in_flight.borrow().contains(node_id)
    }

    fn readiness_state(&self) -> ReadinessState {
        let run = self.run.borrow();
        let in_flight = self.in_flight.borrow();
        let mut state = ReadinessState::default();
        for (id, block) in &run.blocks {
            let started = block.status == WorkflowBlockStatus::Pending && in_flight.contains(id);
            state.status.insert(id.clone(), if started { WorkflowBlockStatus::Queued } else { block.status });
            if let Some(handle) = &block.handle {
                state.handle.insert(id.clone(), handle.clone());
            }
        }
        state
    }

    /// A single-block test's edges: only what ran. An edge is taken when its source finished on its handle AND its target ran (a seeded upstream
    /// block or the tested block itself). The tested block's outgoing edges lead to blocks that did not run, so none of them is taken.
    fn test_node_edge_states(&self) -> IndexMap<String, EdgeState> {
        let mut states = compute_readiness(&*self.def, &self.readiness_state()).edge_states;
        for edge in &self.def.edges {
            let Some(state) = states.get_mut(&edge.id).filter(|state| **state == EdgeState::Live) else { continue };
            if !self.block_status(&edge.target).is_some_and(succeeded_or_failed) {
                *state = EdgeState::Dead;
            }
        }
        states
    }

    fn compute_forced(&self) {
        let run = self.run.borrow();
        let mut forced = self.forced.borrow_mut();
        forced.clear();
        self.root_input.replace(None);
        if let Some(from_node_id) = &run.from_node_id {
            if self.nodes.contains_key(from_node_id) {
                forced.insert(from_node_id.clone());
            }
            return;
        }
        let type_of = |id: &str| self.nodes.get(id).map(|node| node.node_type());
        let triggers: Vec<&String> = self.order.iter().filter(|id| type_of(id).is_some_and(is_trigger_type)).collect();
        if triggers.is_empty() {
            // A trigger-less workflow (manual only): its roots start, reading the manual input. (Loops: a loop edge never makes its target a
            // non-root.)
            let forward = self.def.edges.iter().filter(|edge| self.nodes.contains_key(&edge.source) && !is_loop_edge(*edge));
            let targets: HashSet<&String> = forward.map(|edge| &edge.target).collect();
            forced.extend(self.order.iter().filter(|id| !targets.contains(id)).cloned());
            self.root_input.replace(match &run.trigger_payload {
                Some(WorkflowTriggerPayload::Manual(payload)) => Some(payload.input.clone()),
                Some(WorkflowTriggerPayload::Subworkflow(payload)) => Some(payload.input.clone()),
                _ => None,
            });
            return;
        }
        if let Some(named) = run.trigger.node_id.as_ref().filter(|named| triggers.contains(named)) {
            forced.insert(named.clone());
            return;
        }
        if matches!(&run.trigger_payload, None | Some(WorkflowTriggerPayload::Manual(_) | WorkflowTriggerPayload::Subworkflow(_))) {
            if let Some(manual) = triggers.iter().find(|id| type_of(id) == Some(WorkflowNodeType::TriggerManual)) {
                forced.insert((*manual).clone());
                return;
            }
        }
        forced.extend(triggers.into_iter().cloned());
    }

    /// What a git trigger's run clones its own project at.
    fn git_ref(&self) -> Option<String> {
        let non_empty = |text: &String| Some(text.clone()).filter(|text| !text.is_empty());
        let run = self.run.borrow();
        let Some(WorkflowTriggerPayload::Git(payload)) = &run.trigger_payload else { return None };
        let node = run.trigger.node_id.as_ref().and_then(|id| self.nodes.get(id))?;
        if !matches!(node.config_of::<TriggerGitConfig>()?.repo, GitRepoRef::Project { .. }) {
            return None;
        }
        // A pull request: its head commit (the full `head_sha` when the provider gave one).
        if payload.event == GitTriggerEventKind::PullRequest {
            let pr = payload.pr.as_ref();
            return pr.and_then(|pr| non_empty(&pr.head_sha)).or_else(|| non_empty(&payload.sha)).or_else(|| non_empty(&pr?.head));
        }
        // A release or tag event may carry no sha (a release names its tag): clone at the tag then.
        non_empty(&payload.sha).or_else(|| {
            let tag = payload.tag.as_ref().or(payload.release.as_ref().map(|release| &release.tag))?;
            non_empty(tag).filter(|_| matches!(payload.event, GitTriggerEventKind::Release | GitTriggerEventKind::Tag))
        })
    }

    /// A PR-triggered clone at a sha that failed: the PR's source branch to retry at, once.
    fn pr_branch_fallback(&self, source: &TempProjectSource) -> Option<TempProjectSource> {
        let TempProjectSource::Clone { url, r#ref } = source else { return None };
        let head = match &self.run.borrow().trigger_payload {
            Some(WorkflowTriggerPayload::Git(payload)) if payload.event == GitTriggerEventKind::PullRequest => payload.pr.as_ref()?.head.clone(),
            _ => return None,
        };
        if head.is_empty() || r#ref.as_ref() == Some(&head) || *r#ref != self.git_ref() {
            return None;
        }
        Some(TempProjectSource::Clone { url: url.clone(), r#ref: Some(head) })
    }

    fn result(&self) -> RunResult {
        let run = self.run.borrow();
        let whole = run.final_output_node_id.as_ref().and_then(|id| self.outputs.borrow().get(id).cloned());
        RunResult { summary: to_run_summary(&run), final_output: whole.or_else(|| run.final_output.clone()) }
    }
}

/// The log of one block's execution: every line names its run and block.
struct NodeLog {
    logger: Rc<dyn WorkflowLogger>,
    run_id: String,
    node_id: String,
}
impl NodeLog {
    fn meta(&self, meta: &Value) -> Value {
        let mut all = Map::from_iter([("runId".to_owned(), json!(self.run_id)), ("nodeId".to_owned(), json!(self.node_id))]);
        json::spread(&mut all, meta);
        Value::Object(all)
    }
}
impl WorkflowLogger for NodeLog {
    fn debug(&self, msg: &str, meta: Value) {
        self.logger.debug(msg, self.meta(&meta))
    }
    fn info(&self, msg: &str, meta: Value) {
        self.logger.info(msg, self.meta(&meta))
    }
    fn warn(&self, msg: &str, meta: Value) {
        self.logger.warn(msg, self.meta(&meta))
    }
    fn error(&self, msg: &str, meta: Value) {
        self.logger.error(msg, self.meta(&meta))
    }
}

/// The work behind a wait, as a restart must find it on disk before it starts; `None` for a wait that starts none, or whose work is found without
/// it (a child run has the id bound to its attempt).
fn waited_work(waiting_on: &WaitingOn) -> Option<String> {
    let agent_work = |wait: &AgentWait| json!([wait.session_id, wait.command_id, wait.phase == "creating"]);
    let work = match waiting_on {
        WaitingOn::Agent(wait) => json!(["agent", agent_work(wait)]),
        WaitingOn::Process(wait) => json!(["process", wait.attempt_dir]),
        WaitingOn::Http(wait) => json!(["http", wait.started_at]),
        WaitingOn::Gate(wait) => {
            let launcher = wait.launcher.as_ref().map(|launcher| &launcher.command_id);
            json!(["gate", wait.gate_id, launcher, wait.agent.as_ref().map(agent_work)])
        }
        WaitingOn::Timer(_) | WaitingOn::ChildRun(_) | WaitingOn::Other(_) => return None,
    };
    Some(work.to_string())
}

/// What one attempt asks of the engine.
struct NodeHost {
    engine: Rc<WorkflowRuntimeEngine>,
    a: Rc<ActiveRun>,
    owned: Rc<OwnedBlock>,
    /// Counted within the pass.
    attempt: i64,
    /// Counted across passes: storage's key.
    stored: i64,
    branch: Option<String>,
    signal: AbortSignal,
    /// The work a restart would find on disk ([`waited_work`]).
    recorded: RefCell<Option<String>>,
}
impl NodeHost {
    fn context(&self) -> ExpressionContext {
        self.a.expression_context(&self.owned.node.id, self.attempt, self.branch.as_deref())
    }
    fn context_with_secrets(&self) -> ExpressionContext {
        ExpressionContext { secrets: (*self.a.secrets).clone(), ..self.context() }
    }
}
#[async_trait(?Send)]
impl NodeExecutionHost for NodeHost {
    fn render(&self, template: &str) -> RenderResult {
        let rendered = render_template(template, &self.context_with_secrets(), RenderOptions::default());
        self.a.add_warnings(&self.owned, &rendered.warnings);
        rendered
    }

    fn render_value(&self, template: &str) -> RenderValueResult {
        let rendered = render_template_value(template, &self.context_with_secrets(), RenderValueOptions::default());
        self.a.add_warnings(&self.owned, &rendered.warnings);
        rendered
    }

    fn expression_context(&self) -> ExpressionContext {
        self.context()
    }

    fn own_redact_secrets(&self, template: Option<&str>) -> IndexMap<String, String> {
        if template.is_some_and(|template| self.a.redact_template(template)) {
            self.engine.mark_dirty(&self.a, None);
        }
        self.a.own_redact_secrets()
    }

    async fn set_waiting_on(&self, waiting_on: Option<WaitingOn>) -> Result<()> {
        let Self { engine, a, owned, signal, recorded, .. } = self;
        let node = &owned.node;
        // Stopped (or finalized): nothing more reaches disk, so the executor must not go on to a side effect nobody recorded: the next engine
        // resumes from what run.json last held.
        if !engine.alive(a) || engine.stopping.get() {
            return Err(EngineStoppedError.into());
        }
        let waits = waiting_on.as_ref().is_some_and(is_wait_state);
        let work = waiting_on.as_ref().and_then(waited_work);
        let until = if let Some(WaitingOn::Timer(wait)) = &waiting_on { Some(wait.until.clone()) } else { None };
        owned.with(a, |block| {
            block.waiting_on = waiting_on;
            if waits {
                block.status = WorkflowBlockStatus::Waiting;
                if until.is_some() {
                    block.waiting_until = until;
                }
            } else if block.status == WorkflowBlockStatus::Waiting {
                block.status = WorkflowBlockStatus::Running;
                block.waiting_until = None;
                block.drop_key("waitingUntil");
            }
        });
        if waits {
            // A wait never holds a global slot.
            engine.release_slot(a, &node.id);
        } else if let Some(pool) = engine.pool_for(node.node_type()) {
            if !a.slots.borrow().contains_key(&node.id) && !signal.aborted() {
                // Aborted while waiting: the executor sees its signal.
                if let Ok(release) = pool.acquire(signal, AcquireOptions::default()).await {
                    if engine.alive(a) {
                        a.slots.borrow_mut().insert(node.id.clone(), release);
                    } else {
                        release();
                    }
                }
            }
        }
        engine.mark_dirty(a, Some(&node.id));
        engine.parking.refresh(a);
        let failed = engine.save(a, false).await;
        // The engine stopped while this state was being written: it may not have landed.
        if !engine.alive(a) {
            return Err(EngineStoppedError.into());
        }
        match failed {
            None => {
                recorded.replace(work);
            }
            // Not on disk: work a restart could not find is not started. (Aborted: only stopping is left.)
            Some(detail) if work.is_some() && work != *recorded.borrow() && !signal.aborted() => {
                return Err(WaitNotSavedError { detail }.into());
            }
            Some(_) => {}
        }
        Ok(())
    }

    fn update(&self, patch: NodeRunPatch) {
        let Self { engine, a, owned, .. } = self;
        if !engine.alive(a) || owned.with(a, |block| is_finished_block_status(block.status)) {
            return;
        }
        let patch = redact_patch(&*a.redactor(), &patch);
        owned.with(a, |block| {
            // Every field is named: one added to the patch must be written here.
            let NodeRunPatch {
                activity,
                selection,
                hops,
                session_id,
                logs,
                waiting_until,
                child_run_id,
                warnings: _,
                report,
                gate_id,
                session_note,
            } = patch.clone();
            fn set<T>(field: &mut Option<T>, value: Option<T>) {
                if value.is_some() {
                    *field = value;
                }
            }
            set(&mut block.activity, activity);
            set(&mut block.selection, selection);
            set(&mut block.hops, hops);
            set(&mut block.session_id, session_id);
            set(&mut block.logs, logs);
            set(&mut block.child_run_id, child_run_id);
            set(&mut block.report, report);
            set(&mut block.gate_id, gate_id);
            set(&mut block.session_note, session_note);
            // The order the patches' literals name them in.
            if let Some(waiting_until) = waiting_until {
                block.waiting_until = waiting_until;
                block.note_keys(&["selection", "sessionId", "hops", "waitingUntil", "activity"]);
            } else {
                block.note_keys(&["selection", "sessionId", "hops", "activity"]);
            }
        });
        a.add_warnings(owned, patch.warnings.as_deref().unwrap_or_default());
        engine.mark_dirty(a, Some(&owned.node.id));
        engine.save(a, false).detach();
    }

    async fn attempt_dir(&self) -> Result<String> {
        self.engine.opts.run_store.attempt_dir(&self.a.id(), &self.owned.node.id, self.stored).await
    }

    fn live_inputs(&self) -> Vec<LiveInput> {
        self.a.live_inputs_of(&self.owned.node.id)
    }

    fn step_report(&self) -> Option<WorkflowStepReport> {
        self.owned.with(&self.a, |block| block.report.clone())
    }
}

/// `redactor.value(patch)`. A field that no longer reads once redacted (a secret that spells one of its words) is left out.
fn redact_patch(redactor: &dyn SecretRedactor, patch: &NodeRunPatch) -> NodeRunPatch {
    if let Ok(redacted) = redact_as(redactor, patch) {
        return redacted;
    }
    let Value::Object(mut fields) = redactor.value(json::to_value(patch)) else { return NodeRunPatch::default() };
    let readable = |key: &String, value: &mut Value| {
        json::from_value::<NodeRunPatch>(Value::Object(Map::from_iter([(key.clone(), value.clone())]))).is_ok()
    };
    fields.retain(readable);
    json::from_value(Value::Object(fields)).unwrap_or_default()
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

    /// The engine's gate records. Engine-internal callers (a loop edge at its limit) open a person-decided gate with
    /// `gates().open_person_gate(run_id, spec)` and wait for its decision with `gates().await_gate(run_id, gate_id, signal)` (also after a
    /// restart: the deadline is re-armed from the record).
    pub fn gates(&self) -> &Rc<GateHost> {
        &self.gate_host
    }

    fn this(&self) -> Result<Rc<Self>> {
        Ok(self.me.upgrade().ok_or(EngineStoppedError)?)
    }

    fn now_iso(&self) -> String {
        iso(self.opts.clock.now())
    }

    fn now_ms(&self) -> i64 {
        self.opts.clock.now().ms().unwrap_or(0)
    }

    fn logger(&self) -> &dyn WorkflowLogger {
        &*self.opts.logger
    }

    fn alive(&self, a: &ActiveRun) -> bool {
        !self.stopped.get() && !a.finished.get()
    }

    fn active_run(&self, run_id: &str) -> Option<Rc<ActiveRun>> {
        self.active.borrow().get(run_id).cloned()
    }

    fn active_runs(&self) -> Vec<Rc<ActiveRun>> {
        self.active.borrow().values().cloned().collect()
    }

    fn emit(&self, r#type: WorkflowsEventType, payload: Value) {
        if self.stopped.get() {
            return;
        }
        (self.opts.publish)(r#type, payload);
    }

    fn emit_upserted(&self, workflow_id: &str) {
        if self.stopped.get() {
            return;
        }
        let Some(workflow) = self.opts.store.get(workflow_id) else { return };
        match (self.opts.summarize)(&workflow) {
            Ok(summary) => self.emit(WorkflowsEventType::WorkflowUpserted, json!({ "workflow": json::to_value(&summary) })),
            Err(error) => self.logger().warn("workflow summary failed", json!({ "workflowId": workflow_id, "error": error.message() })),
        }
    }

    fn pool_for(&self, r#type: WorkflowNodeType) -> Option<&Rc<SlotPool>> {
        match r#type {
            WorkflowNodeType::Agent => Some(&self.agent_slots),
            WorkflowNodeType::Code | WorkflowNodeType::Shell => Some(&self.process_slots),
            _ => None,
        }
    }

    // Persistence (coalesced: one save in flight, the next one carries every change made meanwhile)

    /// Saves from this call on, awaited or not; settles with `None` once a write holds the current state, whatever the later ones do; else with why
    /// none did (logged).
    /// `force`: also once stopped.
    fn save(&self, a: &Rc<ActiveRun>, force: bool) -> Promise<Option<String>> {
        if (self.stopped.get() && !force) || a.no_persist.get() {
            return Promise::resolved(None);
        }
        a.run.borrow().note_keys();
        let written = Deferred::new();
        a.save_waiters.borrow_mut().push(written.clone());
        if !a.saving.replace(true) {
            rt::spawn(write_run(self.opts.run_store.clone(), self.opts.logger.clone(), a.clone())).detach();
        }
        written.promise()
    }

    /// `event`: an object, without the keys TS leaves undefined.
    fn append_event(&self, a: &ActiveRun, event: Value) {
        if self.stopped.get() || a.no_persist.get() {
            return;
        }
        let mut record = Map::from_iter([("at".to_owned(), Value::String(self.now_iso()))]);
        json::spread(&mut record, &event);
        let Value::Object(record) = a.redactor().value(Value::Object(record)) else { return };
        let (run_store, logger, run_id) = (self.opts.run_store.clone(), self.opts.logger.clone(), a.id());
        rt::spawn(async move {
            if let Err(error) = run_store.append_event(&run_id, record).await {
                logger.warn("workflow run event append failed", json!({ "runId": run_id, "error": error.message() }));
            }
        })
        .detach();
    }

    // Events (≤ one `workflowRun.updated` per run per interval; the final state is always flushed)

    fn cancel_publish_timer(a: &ActiveRun) {
        let timer = a.publish_timer.take();
        if let Some(timer) = timer {
            timer.cancel();
        }
    }

    fn publish_update(&self, a: &ActiveRun) {
        Self::cancel_publish_timer(a);
        let clean = a.dirty.borrow().is_empty() && a.gates_dirty.borrow().is_empty();
        if clean && !a.summary_dirty.get() && !a.edges_dirty.get() && !a.loops_dirty.get() {
            return;
        }
        let dirty = a.dirty.take();
        let gates_dirty = a.gates_dirty.take();
        let (edges, loops) = (a.edges_dirty.replace(false), a.loops_dirty.replace(false));
        a.summary_dirty.set(false);
        let payload = {
            let run = a.run.borrow();
            WorkflowRunUpdatedPayload {
                run: to_run_summary(&run),
                blocks: dirty.iter().filter_map(|id| run.blocks.get(id)).map(public_block).collect(),
                taken_edges: edges.then(|| run.taken_edges.clone()),
                dead_edges: edges.then(|| run.dead_edges.clone()),
                // gates: whole states of the gates opened, decided, escalated or cancelled since the last event.
                gates: (!gates_dirty.is_empty())
                    .then(|| gates_dirty.iter().filter_map(|id| run.gates.as_ref()?.get(id).cloned()).collect()),
                loop_counters: loops.then(|| run.loop_counters.clone().unwrap_or_default()),
                loop_limits: run.loop_limits.clone().filter(|_| loops),
            }
        };
        a.last_publish_at.set(Some(self.now_ms()));
        self.emit(WorkflowsEventType::WorkflowRunUpdated, json::to_value(&payload));
    }

    fn try_publish(self: &Rc<Self>, a: &Rc<ActiveRun>) {
        a.publish_queued.set(false);
        if !self.alive(a) || a.publish_timer.borrow().is_some() {
            return;
        }
        let elapsed = a.last_publish_at.get().map_or(i64::MAX, |at| self.now_ms() - at);
        if elapsed >= DEFAULT_ENGINE_LIMITS.event_interval_ms {
            self.publish_update(a);
            return;
        }
        let (engine, run) = (self.clone(), a.clone());
        let publish = move || {
            run.publish_timer.replace(None);
            if engine.alive(&run) {
                engine.publish_update(&run);
            }
        };
        let timer = self.opts.clock.set_timeout(Box::new(publish), DEFAULT_ENGINE_LIMITS.event_interval_ms - elapsed);
        a.publish_timer.replace(Some(timer));
    }

    /// Without a block: the run's summary changed.
    fn mark_dirty(self: &Rc<Self>, a: &Rc<ActiveRun>, node_id: Option<&str>) {
        match node_id {
            Some(node_id) => {
                a.dirty.borrow_mut().insert(node_id.to_owned());
            }
            None => a.summary_dirty.set(true),
        }
        if a.publish_queued.replace(true) {
            return;
        }
        let (engine, a) = (self.clone(), a.clone());
        rt::spawn(async move {
            turn().await;
            engine.try_publish(&a);
        })
        .detach();
    }

    fn refresh_current(&self, a: &ActiveRun) {
        let mut run = a.run.borrow_mut();
        let mut best: Option<(String, String)> = None;
        for id in a.in_flight.borrow().iter() {
            let Some(block) = run.blocks.get(id) else { continue };
            let at = block.started_at.as_ref().or(block.queued_at.as_ref()).cloned().unwrap_or_default();
            if best.as_ref().is_none_or(|(_, best)| at >= *best) {
                best = Some((id.clone(), at));
            }
        }
        let Some((node_id, _)) = best else {
            if run.current.take().is_some() {
                run.note_keys();
                a.summary_dirty.set(true);
            }
            return;
        };
        let index = a.order.iter().position(|id| *id == node_id).map_or(0, |at| at + 1);
        if run.current.as_ref().is_some_and(|current| current.node_id == node_id && current.index == index) {
            return;
        }
        let name = a.nodes.get(&node_id).map_or_else(|| node_id.clone(), |node| node.name.clone());
        run.current = Some(WorkflowRunProgress { node_id, name, index, total: a.order.len(), ..Default::default() });
        a.summary_dirty.set(true);
    }

    // Outputs

    /// Redact, cap and (when big) spill an output to its file. The inner error is the block's.
    async fn prepare_output(
        &self,
        run_id: &str,
        node_id: &str,
        attempt: i64,
        value: Option<Value>,
        redactor: &dyn SecretRedactor,
    ) -> Result<std::result::Result<PreparedOutput, WorkflowBlockError>> {
        let limits = DEFAULT_ENGINE_LIMITS;
        let redacted = value.map(|value| redactor.value(value));
        let Some(text) = json_text(redacted.as_ref()) else { return Ok(Ok(PreparedOutput::default())) };
        let bytes = text.len();
        if bytes > limits.max_output_bytes {
            const MIB: usize = 1024 * 1024;
            let message = format!("The block's output is {} MiB; the limit is {} MiB.", bytes.div_ceil(MIB), limits.max_output_bytes / MIB);
            return Ok(Err(WorkflowBlockError::new(WorkflowBlockErrorKind::LimitExceeded, message)));
        }
        // One JSON round trip: what downstream blocks read is exactly what a resume reads back.
        let Ok(whole) = json::parse(&text) else {
            return Ok(Err(internal_error("The block's output cannot be written as JSON.")));
        };
        if bytes <= limits.inline_output_preview_bytes {
            return Ok(Ok(PreparedOutput { output: Some(whole.clone()), whole: Some(whole), ..Default::default() }));
        }
        let output_file = self.opts.run_store.write_output_file(run_id, node_id, attempt, &whole).await?;
        Ok(Ok(PreparedOutput {
            output: Some(Value::String(output_preview(&whole, limits.inline_output_preview_bytes))),
            output_truncated: true,
            output_file: Some(output_file),
            whole: Some(whole),
        }))
    }

    async fn read_whole_output(&self, output: Option<Value>, output_file: Option<&str>) -> Option<Value> {
        if let Some(file) = output_file {
            match self.opts.run_store.read_output_file(file).await {
                Ok(whole) => return Some(whole),
                Err(error) => self.logger().warn("workflow output file unreadable", json!({ "file": file, "error": error.message() })),
            }
        }
        output
    }

    // Block execution

    fn release_slot(&self, a: &ActiveRun, node_id: &str) {
        let release = a.slots.borrow_mut().shift_remove(node_id);
        if let Some(release) = release {
            release();
        }
    }

    /// `report_step_result`'s step: the running pass of an agent block that declares outcomes/outputs and whose recorded
    /// sessions (the agent block's persisted `knownSessionIds`, failover sessions included) hold `session_id`. Matched on the run's own
    /// records, never on the session's `owner.node_id` (a `continue` block reuses another block's chat). When several could match, the most
    /// recently started pass owns the report.
    fn reporting_pass_of(&self, session_id: &str) -> Option<(Rc<ActiveRun>, Rc<WorkflowNode>)> {
        let mut best: Option<(Rc<ActiveRun>, Rc<WorkflowNode>, String)> = None;
        for a in self.active_runs() {
            if !self.alive(&a) {
                continue;
            }
            let run = a.run.borrow();
            for (id, block) in &run.blocks {
                let working = matches!(block.status, WorkflowBlockStatus::Running | WorkflowBlockStatus::Waiting);
                if block.r#type != WorkflowNodeType::Agent || !working || !a.in_flight.borrow().contains(id) {
                    continue;
                }
                let Some(WaitingOn::Agent(waiting)) = &block.waiting_on else { continue };
                let Some(node) = a.nodes.get(id).filter(|node| report_required(&step_report_decl(&***node))) else { continue };
                let known = waiting.state.get("knownSessionIds").and_then(Value::as_array);
                let mut sessions = known.into_iter().flatten().filter_map(Value::as_str).chain([waiting.session_id.as_str()]);
                if !sessions.any(|known| !known.is_empty() && known == session_id) {
                    continue;
                }
                let started_at = block.started_at.clone().unwrap_or_default();
                if best.as_ref().is_none_or(|(_, _, best)| started_at > *best) {
                    best = Some((a.clone(), node.clone(), started_at));
                }
            }
        }
        best.map(|(a, node, _)| (a, node))
    }

    async fn current_branch(&self, path: &str) -> Option<String> {
        let branch = self.opts.services.projects.current_branch(path).await.ok().flatten();
        turn().await;
        branch
    }

    /// Retained runs a gate list with `include_decided` reads: the newest, across workflows, bounded.
    async fn retained_runs(&self) -> Vec<PersistedRun> {
        let run_store = &self.opts.run_store;
        let mut ids: IndexSet<String> = self.opts.store.list().iter().map(|workflow| workflow.id.clone()).collect();
        ids.extend(run_store.workflow_ids());
        let mut summaries: Vec<WorkflowRunSummary> = Vec::new();
        for id in ids {
            let page = run_store.list_for_workflow(&id, ListRunsOptions { before: None, limit: 20 }).await;
            let runs = page.map(|page| page.runs).unwrap_or_default();
            summaries.extend(runs.into_iter().filter(|summary| !is_run_active(summary.status) && summary.status != WorkflowRunStatus::Skipped));
        }
        sort::sort_by(&mut summaries, |x: &WorkflowRunSummary, y| str16::compare(&y.queued_at, &x.queued_at));
        let mut runs = Vec::new();
        for summary in summaries.iter().take(200) {
            let run = run_store.load(&summary.id).await.ok().flatten();
            runs.extend(run.filter(|run| run.gates.as_ref().is_some_and(|gates| !gates.is_empty())));
        }
        runs
    }

    /// Runs `owned`'s executor once. `None`: the engine stopped while the block persisted its wait state, so there is no result.
    async fn run_executor(
        self: &Rc<Self>,
        a: &Rc<ActiveRun>,
        owned: &Rc<OwnedBlock>,
        attempt: i64,
        signal: &AbortSignal,
        resume_from: Option<WaitingOn>,
        project: ProjectContext,
    ) -> Option<NodeResult> {
        let node = &owned.node;
        let Some(executor) = self.opts.executors.get(&node.node_type()).cloned() else {
            let message = format!("No executor is installed for \"{}\" blocks.", node.node_type().as_str());
            return Some(NodeResult::failed(internal_error(message)));
        };
        // Loops: storage is keyed by the attempt counted across passes (`storage_attempt`).
        let stored = owned.with(a, |block| storage_attempt(block, Some(attempt)));
        let branch = self.current_branch(&project.path).await;
        let run_id = a.id();
        let host = NodeHost {
            engine: self.clone(),
            a: a.clone(),
            owned: owned.clone(),
            attempt,
            stored,
            branch,
            signal: signal.clone(),
            recorded: RefCell::new(resume_from.as_ref().and_then(waited_work)),
        };
        let (started_at, r#loop) = {
            let started_at = owned.with(a, |block| block.started_at.clone());
            let state = owned.with(a, |block| block.clone());
            (started_at.unwrap_or_else(|| self.now_iso()), node_loop_context(&a.run.borrow(), &a.def, &state))
        };
        let depth = a.run.borrow().depth;
        let ctx = NodeExecutionContext {
            run_id: run_id.clone(),
            workflow: a.def.clone(),
            node: node.clone(),
            attempt: stored,
            signal: signal.clone(),
            project,
            secrets: a.secrets.clone(),
            redact_secrets: a.redact_secrets.borrow().clone(),
            resume_from,
            r#loop,
            timeout_ms: block_timeout_ms(node),
            depth,
            started_at: Some(started_at),
            services: self.services.clone(),
            log: Rc::new(NodeLog { logger: self.opts.logger.clone(), run_id, node_id: node.id.clone() }),
            host: Rc::new(host),
        };
        let result = executor.execute(Rc::new(ctx)).await;
        // A block that ends at once (a Stop, say) ends after the ones started with it have reached their executors.
        turn().await;
        if result.as_ref().is_err_and(|error| error.is::<WaitNotSavedError>()) {
            // An earlier step of this block may still be at work (an agent turn to interrupt).
            if let Some(waiting_on) = owned.with(a, |block| block.waiting_on.clone()) {
                self.stop_wait(a, owned, waiting_on).await?;
            }
        }
        match result {
            Ok(result) => Some(result),
            // The engine stopped while the block persisted its wait state: no result. The block keeps what run.json last held and resumes
            // after the restart (never recorded as failed).
            Err(error) if error.is::<EngineStoppedError>() => None,
            Err(_) if signal.aborted() => Some(NodeResult::Cancelled),
            Err(error) => Some(NodeResult::failed(match error.downcast_ref::<UnreadableConfig>() {
                Some(unread) => WorkflowBlockError::new(unread.kind.clone(), &unread.message),
                None => internal_error(error.message()),
            })),
        }
    }

    /// Stops the work a recorded wait names (an agent turn, a process, a child run): its executor resumes the wait under an aborted signal, which
    /// stops it the way a cancel does. `None` when the engine stopped meanwhile.
    fn stop_wait<'a>(
        self: &'a Rc<Self>,
        a: &'a Rc<ActiveRun>,
        owned: &'a Rc<OwnedBlock>,
        waiting_on: WaitingOn,
    ) -> LocalBoxFuture<'a, Option<NodeResult>> {
        Box::pin(async move {
            let stop = AbortController::new();
            stop.abort();
            let held = a.project.borrow().clone();
            let project =
                held.unwrap_or_else(|| ProjectContext { path: a.run.borrow().project_path.clone().unwrap_or_default(), ..Default::default() });
            let attempt = owned.with(a, |block| block.attempt);
            self.run_executor(a, owned, attempt, &stop.signal(), Some(waiting_on), project).await
        })
    }

    /// `result`, of a block that ended before its executor ran: what a resumed wait left at work is stopped first.
    async fn ended_early(
        self: &Rc<Self>,
        a: &Rc<ActiveRun>,
        owned: &Rc<OwnedBlock>,
        resume_from: Option<WaitingOn>,
        result: NodeResult,
    ) -> Option<NodeResult> {
        if let Some(waiting_on) = resume_from {
            self.stop_wait(a, owned, waiting_on).await?;
        }
        self.alive(a).then_some(result)
    }

    /// The attempts of one block; `None` when the engine stopped or the run was finalized meanwhile.
    async fn attempt_loop(
        self: &Rc<Self>,
        a: &Rc<ActiveRun>,
        owned: &Rc<OwnedBlock>,
        signal: &AbortSignal,
        resume: Option<WaitingOn>,
    ) -> Option<NodeResult> {
        let node = &owned.node;
        let clock = &self.opts.clock;
        let mut resume_from = resume;
        let mut attempt = owned.with(a, |block| block.attempt);

        let retry_at = match &resume_from {
            Some(WaitingOn::Timer(wait)) if wait.purpose == TimerPurpose::RetryDelay => Some(Date::parse(&wait.until)),
            _ => None,
        };
        if let Some(until) = retry_at {
            let reached = sleep_until(clock, until, signal).await && self.parking.admission(a, signal).await;
            if !self.alive(a) {
                return None;
            }
            owned.with(a, clear_wait);
            if !reached {
                return Some(NodeResult::Cancelled);
            }
            resume_from = None;
        }
        if resume_from.is_some() && signal.aborted() {
            return self.ended_early(a, owned, resume_from, NodeResult::Cancelled).await;
        }

        if resume_from.is_none() {
            let disabled = node.disabled == Some(true);
            let pin = a.pin_for(node);
            if disabled || pin.is_some() {
                let now = self.now_iso();
                owned.with(a, |block| {
                    block.started_at = Some(now);
                    block.attempt = block.attempt.max(1);
                });
            }
            if disabled {
                // An agent block with outcomes passes through on its first outcome.
                let output = if is_trigger_type(node.node_type()) { a.trigger_value() } else { a.input_of(&node.id) };
                return Some(NodeResult::Succeeded { output, handle: Some(pass_through_handle(&**node)), warnings: None });
            }
            if let Some((value, handle)) = pin {
                owned.with(a, |block| block.pinned = Some(true));
                return Some(NodeResult::Succeeded { output: Some(value), handle: Some(handle), warnings: None });
            }
        }

        let mut project = a.project.borrow().clone().unwrap_or_default();
        if let Some(wanted) = node.project_override.as_ref().filter(|wanted| !wanted.is_empty()) {
            let resolved = self.opts.services.projects.resolve_existing(wanted).await.ok().flatten();
            if !self.alive(a) {
                return None;
            }
            let Some(resolved) = resolved else {
                let message = format!("The project \"{wanted}\" does not exist.");
                let missing = NodeResult::failed(WorkflowBlockError::new(WorkflowBlockErrorKind::ProjectMissing, message));
                return self.ended_early(a, owned, resume_from, missing).await;
            };
            project = resolved;
        }

        loop {
            let resuming = resume_from.is_some();
            if !resuming {
                attempt += 1;
            }
            let resuming_a_wait = resume_from.as_ref().is_some_and(is_wait_state);
            let has_slot = a.slots.borrow().contains_key(&node.id);
            if let Some(pool) = self.pool_for(node.node_type()).filter(|_| !has_slot && !resuming_a_wait) {
                if !resuming && owned.with(a, |block| block.status) != WorkflowBlockStatus::Queued {
                    let now = self.now_iso();
                    owned.with(a, |block| {
                        block.status = WorkflowBlockStatus::Queued;
                        block.queued_at = Some(now);
                    });
                    self.mark_dirty(a, Some(&node.id));
                }
                let acquired = pool.acquire(signal, AcquireOptions { force: resuming }).await;
                // Every block of this step is in flight before one goes on.
                turn().await;
                match acquired {
                    Ok(release) => {
                        if !self.alive(a) {
                            release();
                            return None;
                        }
                        a.slots.borrow_mut().insert(node.id.clone(), release);
                    }
                    Err(_) if !self.alive(a) => return None,
                    Err(_) => return self.ended_early(a, owned, resume_from, NodeResult::Cancelled).await,
                }
            }
            // The engine is stopping: an attempt not marked running yet never starts. The block stays pending/queued (or keeps its WaitingOn)
            // as run.json holds it, and runs after the restart (a fresh side-effecting attempt started now would be found "interrupted").
            if self.stopping.get() {
                self.release_slot(a, &node.id);
                return None;
            }
            let now = self.now_iso();
            owned.with(a, |block| {
                block.attempt = attempt;
                if !resuming {
                    block.status = WorkflowBlockStatus::Running;
                    block.started_at = Some(now);
                    block.ended_at = None;
                    block.error = None;
                    clear_wait(block);
                    block.handle = None;
                    // A new attempt reports afresh: an earlier attempt's report never finishes this one.
                    block.report = None;
                } else {
                    block.status = if resuming_a_wait { WorkflowBlockStatus::Waiting } else { WorkflowBlockStatus::Running };
                }
            });
            if !resuming {
                self.append_event(a, json!({ "type": "block.started", "nodeId": node.id, "attempt": attempt }));
            }
            self.refresh_current(a);
            self.mark_dirty(a, Some(&node.id));
            self.save(a, false).detach();
            if signal.aborted() {
                return self.ended_early(a, owned, resume_from, NodeResult::Cancelled).await;
            }

            let result = self.run_executor(a, owned, attempt, signal, resume_from.take(), project.clone()).await?;
            if !self.alive(a) {
                return None;
            }
            self.release_slot(a, &node.id);

            let retried = match &result {
                NodeResult::Failed { error, .. } if is_retryable(error) && attempt < max_tries_of(node) => {
                    (!signal.aborted() && a.ending.borrow().is_none()).then(|| a.redact_error(error))
                }
                _ => None,
            };
            let Some(error) = retried else { return Some(result) };
            let until = Date::new(clock.now().get_time() + retry_delay_ms(node));
            let event = json!({ "type": "block.retry", "nodeId": node.id, "attempt": attempt, "error": json::to_value(&error) });
            owned.with(a, |block| {
                block.error = Some(error);
                block.status = WorkflowBlockStatus::Waiting;
                block.waiting_on = Some(TimerWait { until: iso(until), purpose: TimerPurpose::RetryDelay, extra: Map::new() }.into());
                block.waiting_until = Some(iso(until));
            });
            self.mark_dirty(a, Some(&node.id));
            self.append_event(a, event);
            self.parking.refresh(a);
            self.save(a, false).await;
            // gates: a parked run whose retry would un-park it while the run cap is full waits its turn.
            let reached = sleep_until(clock, until, signal).await && self.parking.admission(a, signal).await;
            if !self.alive(a) {
                return None;
            }
            owned.with(a, clear_wait);
            if !reached {
                return Some(NodeResult::Cancelled);
            }
        }
    }

    fn fail_run(self: &Rc<Self>, a: &Rc<ActiveRun>, ending: Ending) {
        if a.ending.borrow().is_some() {
            return;
        }
        a.ending.replace(Some(ending));
        self.abort_run(a);
    }

    /// Loops: the loop edge a just-finished block's handle carries. Under its limit: counted, its reset set gets a new
    /// pass ([`apply_loop_reset`]) and the blocks of the set still running are stopped (after this state is saved: the caller saves
    /// synchronously). At its limit: the block waits on a loop-limit gate (a gate wait with `loop_limit` and a gate id minted now, saved with
    /// this finish; [`wait_at_loop_limit`](Self::wait_at_loop_limit) then opens and awaits it). Returns the run event to record, or `None` when
    /// no loop edge applies. Never in a single-block test, nor once the run ends.
    fn take_loop_edge(self: &Rc<Self>, a: &Rc<ActiveRun>, owned: &Rc<OwnedBlock>) -> Option<LoopTaken> {
        let node = &owned.node;
        let block = owned.with(a, |block| block.clone());
        if block.status != WorkflowBlockStatus::Succeeded || a.ending.borrow().is_some() || a.run.borrow().test_node_only == Some(true) {
            return None;
        }
        let edge = loop_edge_taken(&a.def, &node.id, block.handle.as_deref())?;
        let target_name = a.nodes.get(&edge.target)?.name.clone();
        // A disabled block passed through on its first outcome / choice: looping would only repeat that (the validator warns,
        // `loop_from_disabled`). The path ends at its loop handle.
        if node.disabled == Some(true) {
            a.add_warnings(owned, &[format!("{} is disabled: its loop back to {target_name} is not taken.", node.name)]);
            return None;
        }
        let (count, limit) = {
            let run = a.run.borrow();
            (loop_count(&run, &edge.id), loop_limit(&run, &edge))
        };
        if count >= limit {
            // Loops: at its limit the person decides (loops/limit.rs). The output stays; the block is in flight again, waiting, until the gate
            // is decided.
            let gate_id = (self.opts.mint_id)();
            let now = self.opts.clock.now();
            let wait = GateWait {
                gate_id: gate_id.clone(),
                opened_at: iso(now),
                phase: WorkflowGatePhase::Person,
                phase_started_at: iso(now),
                phase_deadline_at: iso(person_deadline(now, None)),
                decider: GateWaitDecider { kind: WorkflowGateDeciderKind::Human, label: PERSON_LABEL.to_owned() },
                loop_limit: Some(GateWaitLoopLimit { edge_id: edge.id.clone(), handle: block.handle.clone().unwrap_or_default() }),
                ..Default::default()
            };
            owned.with(a, |block| {
                block.status = WorkflowBlockStatus::Waiting;
                block.waiting_on = Some(wait.into());
                // A Gate block keeps naming its own gate; any other block names the one it waits on.
                if node.node_type() != WorkflowNodeType::Gate {
                    block.gate_id = Some(gate_id.clone());
                }
                block.handle = None;
                block.ended_at = None;
            });
            let event =
                json!({ "type": "loop.limit", "edgeId": edge.id, "nodeId": node.id, "count": count, "limit": limit, "gateId": gate_id });
            return Some(LoopTaken { at_limit: true, event });
        }
        let whole = a.outputs.borrow().get(&node.id).cloned();
        let feedback = loop_feedback_of(node, &block, whole.as_ref().or(block.output.as_ref()));
        let feedback = feedback.map(|feedback| a.redactor().text(&feedback));
        let now = self.now_iso();
        let reset = {
            let mut run = a.run.borrow_mut();
            let before: Vec<_> = {
                let executions = a.executions.borrow();
                executions.iter().filter_map(|(id, execution)| Some((id.clone(), execution.clone(), run.blocks.get(id)?.clone()))).collect()
            };
            let reset = apply_loop_reset(LoopResetInput {
                run: &mut run,
                def: &a.def,
                edge: &edge,
                source_id: &node.id,
                in_flight: &a.in_flight.borrow(),
                feedback,
                now: &now,
            });
            // Every execution of a reset block keeps the pass it runs, archived: the run's block is the next one.
            for (id, execution, block) in before {
                if reset.reset.contains(&id) {
                    execution.supersede(block);
                }
            }
            reset
        };
        for id in &reset.unfinished {
            a.outputs.borrow_mut().shift_remove(id);
        }
        a.dirty.borrow_mut().extend(reset.reset.iter().cloned());
        a.loops_dirty.set(true);
        a.summary_dirty.set(true);
        // Stopped only once the reset is on disk: a restart before then finds the blocks as they were (the source re-finishes and takes its
        // loop again); one after it finds each stopped pass's `interrupted_from` and stops its wait then (`resume_interruptions`). A stopping
        // engine stops nothing: the next one does.
        if !reset.interrupt.is_empty() {
            let saved = self.save(a, false);
            let (engine, a, interrupt) = (self.clone(), a.clone(), reset.interrupt.clone());
            rt::spawn(async move {
                saved.await;
                turn().await;
                if !engine.alive(&a) || engine.stopping.get() {
                    return;
                }
                for id in interrupt {
                    let abort = a.block_aborts.borrow().get(&id).cloned();
                    if let Some(abort) = abort {
                        abort.abort();
                    }
                }
            })
            .detach();
        }
        let mut event = json!({
            "type": "loop.taken",
            "edgeId": edge.id,
            "nodeId": node.id,
            "target": edge.target,
            "count": count + 1,
            "limit": limit,
            "reset": reset.reset,
            "interrupted": reset.interrupt,
        });
        // TS's limit is undefined then, which JSON leaves out.
        if let Some(event) = event.as_object_mut().filter(|_| limit == NO_LOOP_LIMIT) {
            event.shift_remove("limit");
        }
        Some(LoopTaken { at_limit: false, event })
    }

    /// Fails only when an output cannot be written to its file.
    async fn finish_block(self: &Rc<Self>, a: &Rc<ActiveRun>, owned: &Rc<OwnedBlock>, result: NodeResult) -> Result<()> {
        let node = &owned.node;
        // Loops: a reset (before, or during an await below) replaced this block with its next pass: this result belongs to the pass it
        // archived, and changes nothing.
        let gone = || !self.alive(a) || owned.superseded();
        if gone() {
            return Ok(());
        }
        owned.with(a, clear_wait);
        let run_id = a.id();
        let attempt = owned.with(a, |block| storage_attempt(block, None));
        let stopped = matches!(result, NodeResult::Stopped { .. });
        let redactor = a.redactor();
        let fail = |error: WorkflowBlockError| {
            owned.with(a, |block| {
                block.status = WorkflowBlockStatus::Failed;
                block.handle = Some("error".into());
                block.error = Some(error);
            })
        };
        match result {
            NodeResult::Succeeded { output, handle, warnings } => {
                a.add_warnings(owned, warnings.as_deref().unwrap_or_default());
                let prepared = self.prepare_output(&run_id, &node.id, attempt, output, &*redactor).await?;
                if gone() {
                    return Ok(());
                }
                match prepared {
                    Err(error) => owned.with(a, |block| {
                        block.status = WorkflowBlockStatus::Failed;
                        block.error = Some(error);
                        block.handle = Some("error".into());
                        block.note_keys(&["error", "handle"]);
                    }),
                    Ok(prepared) => owned.with(a, |block| {
                        a.apply_output(block, prepared);
                        block.status = WorkflowBlockStatus::Succeeded;
                        block.handle = Some(handle.filter(|handle| !handle.is_empty()).unwrap_or_else(|| "success".into()));
                        block.error = None;
                    }),
                }
            }
            NodeResult::Failed { error, output } => {
                fail(a.redact_error(&error));
                if output.is_some() {
                    let prepared = self.prepare_output(&run_id, &node.id, attempt, output, &*redactor).await?;
                    if gone() {
                        return Ok(());
                    }
                    match prepared {
                        Err(error) => a.add_warnings(owned, &[format!("The output was dropped: {}", error.message)]),
                        Ok(prepared) => owned.with(a, |block| a.apply_output(block, prepared)),
                    }
                }
            }
            NodeResult::Stopped { r#as, message, output } => {
                let prepared = self.prepare_output(&run_id, &node.id, attempt, output, &*redactor).await?;
                if gone() {
                    return Ok(());
                }
                match prepared {
                    Err(error) => a.add_warnings(owned, &[format!("The Stop value was dropped: {}", error.message)]),
                    Ok(prepared) => owned.with(a, |block| a.apply_output(block, prepared)),
                }
                let message = message.map(|message| redactor.text(&message));
                let stopped_by = || format!("Stopped by {}.", node.name);
                let success = r#as == StopAs::Success;
                if success {
                    owned.with(a, |block| {
                        block.status = WorkflowBlockStatus::Succeeded;
                        block.handle = Some("success".into());
                    });
                } else {
                    fail(WorkflowBlockError::new(WorkflowBlockErrorKind::Stopped, message.clone().unwrap_or_else(stopped_by)));
                }
                let ending = Ending {
                    status: if success { WorkflowRunStatus::Stopped } else { WorkflowRunStatus::Failed },
                    error: message.or_else(|| (r#as == StopAs::Failure).then(stopped_by)),
                    error_kind: None,
                    final_output_node_id: Some(node.id.clone()),
                };
                self.fail_run(a, ending);
            }
            NodeResult::Cancelled if a.ending.borrow().is_none() => {
                // Nothing cancelled the run: a block that reports "cancelled" by itself did not do its work, and must not let the run end
                // succeeded with its downstream skipped.
                let message = "The block stopped without finishing, though the run was not cancelled.";
                fail(WorkflowBlockError::new(WorkflowBlockErrorKind::Interrupted, message));
            }
            NodeResult::Cancelled => owned.with(a, |block| {
                block.status = WorkflowBlockStatus::Cancelled;
                block.handle = None;
            }),
        }
        let now = self.now_iso();
        owned.with(a, |block| block.ended_at = Some(now));
        // Loops: the handle it finished on may carry a loop edge: taken (a new pass of the reset set) or at its limit (the person is asked).
        // Synchronous with the save below: `run.json` never holds a source finished on a loop handle whose loop was not taken.
        let taken = self.take_loop_edge(a, owned);
        self.mark_dirty(a, Some(&node.id));
        // Loops: at its limit the block has not finished: it waits on the person (`wait_at_loop_limit`).
        let at_limit = taken.as_ref().is_some_and(|taken| taken.at_limit);
        let (status, error) = owned.with(a, |block| (block.status, block.error.clone()));
        if !at_limit {
            self.append_block_finished(a, owned);
        }
        if let Some(taken) = taken {
            self.append_event(a, taken.event);
        }
        if at_limit {
            self.parking.refresh(a);
        }
        self.save(a, false).detach();
        if status == WorkflowBlockStatus::Failed && !stopped && !a.has_error_edge(&node.id) {
            let message = error.map_or_else(|| "failed".to_owned(), |error| error.message);
            self.fail_run(a, Ending::failed(format!("{}: {message}", node.name)));
        }
        Ok(())
    }

    fn append_block_finished(&self, a: &ActiveRun, owned: &OwnedBlock) {
        let (status, attempt, error) = owned.with(a, |block| (block.status, block.attempt, block.error.clone()));
        let mut event = json!({ "type": "block.finished", "nodeId": owned.node.id, "status": status.as_str(), "attempt": attempt });
        if let (Some(event), Some(error)) = (event.as_object_mut(), error) {
            event.insert("error".into(), json::to_value(&error));
        }
        self.append_event(a, event);
    }

    /// Loops: a block whose loop edge was at its limit waits on a person-decided loop-limit gate
    /// ([`take_loop_edge`](Self::take_loop_edge) persisted the wait, gate id included, with the block's finish). Opens the gate unless it
    /// exists (a restart in between), awaits it, then: `allow` raises the edge's limit for this run by one and takes the loop; `stop` or expiry
    /// fails the pass with `loop_limit`. False when the engine stopped meanwhile (the wait resumes from run.json after a restart).
    async fn wait_at_loop_limit(self: &Rc<Self>, a: &Rc<ActiveRun>, owned: &Rc<OwnedBlock>, signal: &AbortSignal) -> Result<bool> {
        let waiting_on = owned.with(a, |block| block.waiting_on.clone());
        let Some((wait, limit)) = is_loop_limit_wait(waiting_on.as_ref()) else { return Ok(true) };
        let Some(edge) = a.def.edges.iter().filter(|edge| edge.id == limit.edge_id).find_map(LoopEdge::of) else {
            let error = WorkflowBlockError {
                detail: Some(json!({ "edgeId": limit.edge_id })),
                ..WorkflowBlockError::new(
                    WorkflowBlockErrorKind::LoopLimit,
                    format!("{}'s loop edge is gone from the run's definition.", owned.node.name),
                )
            };
            self.finish_block(a, owned, NodeResult::failed(error)).await?;
            return Ok(true);
        };
        match self.decide_at_loop_limit(a, owned, &wait.gate_id, edge, &limit.handle, signal).await {
            Err(error) if error.is::<EngineStoppedError>() || !self.alive(a) => Ok(false),
            Err(error) => {
                self.gate_host.cancel(&a.id(), &wait.gate_id);
                Err(error)
            }
            decided => decided,
        }
    }

    /// The `try` block of [`wait_at_loop_limit`](Self::wait_at_loop_limit).
    async fn decide_at_loop_limit(
        self: &Rc<Self>,
        a: &Rc<ActiveRun>,
        owned: &Rc<OwnedBlock>,
        gate_id: &str,
        edge: LoopEdge,
        handle: &str,
        signal: &AbortSignal,
    ) -> Result<bool> {
        let (node, run_id, gates) = (&owned.node, a.id(), &self.gate_host);
        let limit = loop_limit(&a.run.borrow(), &edge);
        let facts = LoopLimitFacts {
            source_name: node.name.clone(),
            target_name: a.nodes.get(&edge.target).map_or_else(|| edge.target.clone(), |target| target.name.clone()),
            limit,
        };
        if gates.get(&run_id, gate_id).is_none() {
            let spec = OpenPersonGateSpec {
                gate_id: Some(gate_id.to_owned()),
                node_id: node.id.clone(),
                pass: Some(owned.with(a, |block| block.pass).unwrap_or(1)),
                source: WorkflowGateSource::LoopLimit,
                edge_id: Some(edge.id.clone()),
                question: clip_chars(&loop_limit_question(&facts), WORKFLOW_LIMITS.gate_question_chars).text,
                details: Some(loop_limit_details(&facts, a.has_error_edge(&node.id))),
                choices: LOOP_LIMIT_CHOICES.clone(),
            };
            gates.open_person_gate(&run_id, spec).await?;
        }
        if !self.alive(a) {
            return Ok(false);
        }
        let outcome = gates.await_gate(&run_id, gate_id, signal).await?;
        if !self.alive(a) {
            return Ok(false);
        }
        if owned.superseded() {
            // A loop reset ran this block again (an outer loop): its question is moot.
            gates.cancel(&run_id, gate_id);
            return Ok(true);
        }
        let end = match outcome {
            PersonGateResult::Cancelled => {
                gates.cancel(&run_id, gate_id);
                self.finish_block(a, owned, NodeResult::Cancelled).await?;
                return Ok(true);
            }
            PersonGateResult::Expired { .. } => Some(LoopLimitEnd::Expired),
            PersonGateResult::Decided { decision, .. } => (decision.choice != LOOP_LIMIT_ALLOW).then_some(LoopLimitEnd::Stopped),
        };
        if let Some(end) = end {
            let error = a.redact_error(&loop_limit_error(&LoopLimitInput { edge, facts }, end));
            self.finish_block(a, owned, NodeResult::failed(error)).await?;
            return Ok(true);
        }
        // Allowed: one more loop for this run, taken now (synchronously with its save).
        {
            let mut run = a.run.borrow_mut();
            let raised = limit.max(loop_count(&run, &edge.id)) + 1;
            run.loop_limits.get_or_insert_default().insert(edge.id.clone(), raised);
        }
        a.loops_dirty.set(true);
        let now = self.now_iso();
        owned.with(a, |block| {
            clear_wait(block);
            block.status = WorkflowBlockStatus::Succeeded;
            block.handle = Some(handle.to_owned());
            block.ended_at = Some(now);
        });
        let taken = self.take_loop_edge(a, owned);
        self.mark_dirty(a, Some(&node.id));
        let (status, attempt) = owned.with(a, |block| (block.status, block.attempt));
        self.append_event(a, json!({ "type": "block.finished", "nodeId": node.id, "status": status.as_str(), "attempt": attempt }));
        if let Some(taken) = taken {
            self.append_event(a, taken.event);
        }
        self.parking.refresh(a);
        self.save(a, false).detach();
        Ok(true)
    }

    async fn execute_block(self: Rc<Self>, a: Rc<ActiveRun>, node: Rc<WorkflowNode>, resume: Option<WaitingOn>) {
        let node_id = node.id.clone();
        // Loops: the pass this execution runs. A loop reset replaces the run's block (and stops this execution): whatever it then reports
        // belongs to the archived pass.
        let owned = Rc::new(OwnedBlock::new(node));
        a.executions.borrow_mut().insert(node_id.clone(), owned.clone());
        let block_abort = Rc::new(AbortController::new());
        a.block_aborts.borrow_mut().insert(node_id.clone(), block_abort.clone());
        let run_signal = a.abort.signal();
        let ended = block_abort.clone();
        let on_run_abort = run_signal.on_abort(move |_| ended.abort());
        if run_signal.aborted() {
            block_abort.abort();
        }
        // No result (the engine stopped, or the run ended, meanwhile): the walk must not go on past this block. It is unfinished, and resumes
        // from run.json after the restart.
        let mut unfinished = false;
        match self.execute_owned(&a, &owned, resume, &block_abort.signal()).await {
            Ok(finished) => unfinished = !finished,
            Err(error) => {
                self.logger().error("workflow block crashed", json!({ "runId": a.id(), "nodeId": node_id, "error": error.message() }));
                if self.alive(&a) {
                    // Without an output it cannot fail.
                    let _ = self.finish_block(&a, &owned, NodeResult::failed(internal_error(error.message()))).await;
                }
            }
        }
        // Never within the walk step that started this block.
        turn().await;
        run_signal.off(on_run_abort);
        {
            let mut aborts = a.block_aborts.borrow_mut();
            if aborts.get(&node_id).is_some_and(|current| Rc::ptr_eq(current, &block_abort)) {
                aborts.shift_remove(&node_id);
            }
            let mut executions = a.executions.borrow_mut();
            if executions.get(&node_id).is_some_and(|current| Rc::ptr_eq(current, &owned)) {
                executions.shift_remove(&node_id);
            }
        }
        self.release_slot(&a, &node_id);
        a.in_flight.borrow_mut().shift_remove(&node_id);
        // Loops: the pass a reset stopped has stopped: nothing left for a restart to stop.
        if !unfinished && self.alive(&a) && owned.superseded() && a.settle_interrupted(&node_id) {
            self.mark_dirty(&a, Some(&node_id));
            self.save(&a, false).detach();
        }
        if self.alive(&a) && !unfinished {
            self.refresh_current(&a);
            self.mark_dirty(&a, None);
            self.step(&a);
        }
    }

    /// The `try` block of [`execute_block`](Self::execute_block): whether the block finished.
    async fn execute_owned(
        self: &Rc<Self>,
        a: &Rc<ActiveRun>,
        owned: &Rc<OwnedBlock>,
        resume: Option<WaitingOn>,
        signal: &AbortSignal,
    ) -> Result<bool> {
        if is_loop_limit_wait(resume.as_ref()).is_some() {
            // Loops: resumed at a loop's limit (after a restart): the gate, never the block's executor.
            owned.with(a, |block| block.status = WorkflowBlockStatus::Waiting);
            return self.wait_at_loop_limit(a, owned, signal).await;
        }
        let result = self.attempt_loop(a, owned, signal, resume).await;
        // Never within the walk step that started this block.
        turn().await;
        let Some(result) = result else { return Ok(false) };
        self.finish_block(a, owned, result).await?;
        let at_limit = owned.with(a, |block| is_loop_limit_wait(block.waiting_on.as_ref()).is_some());
        if self.alive(a) && !owned.superseded() && at_limit {
            return self.wait_at_loop_limit(a, owned, signal).await;
        }
        Ok(true)
    }

    /// Its execution starts now; a block that is in flight is left alone.
    fn start_block(self: &Rc<Self>, a: &Rc<ActiveRun>, node_id: &str, resume: Option<WaitingOn>) {
        let Some(node) = a.nodes.get(node_id).cloned() else { return };
        let Some(status) = a.block_status(node_id) else { return };
        if a.in_flight.borrow().contains(node_id) {
            return;
        }
        if resume.is_none() && status == WorkflowBlockStatus::Pending {
            let now = self.now_iso();
            a.with_block(node_id, |block| {
                block.status = WorkflowBlockStatus::Queued;
                block.queued_at = Some(now);
            });
            self.mark_dirty(a, Some(node_id));
        }
        a.in_flight.borrow_mut().insert(node_id.to_owned());
        rt::spawn(self.clone().execute_block(a.clone(), node, resume)).detach();
    }

    // The walk

    fn apply_edges(self: &Rc<Self>, a: &Rc<ActiveRun>, edge_states: &IndexMap<String, EdgeState>) {
        let of = |state: EdgeState| -> Vec<String> {
            a.def.edges.iter().filter(|edge| edge_states.get(&edge.id) == Some(&state)).map(|edge| edge.id.clone()).collect()
        };
        let (taken, dead) = (of(EdgeState::Live), of(EdgeState::Dead));
        {
            let mut run = a.run.borrow_mut();
            if taken == run.taken_edges && dead == run.dead_edges {
                return;
            }
            run.taken_edges = taken;
            run.dead_edges = dead;
        }
        a.edges_dirty.set(true);
        self.mark_dirty(a, None);
    }

    fn step(self: &Rc<Self>, a: &Rc<ActiveRun>) {
        if !self.alive(a) {
            return;
        }
        let idle = || a.in_flight.borrow().is_empty();
        if a.ending.borrow().is_some() {
            if idle() && a.phase.get() != RunPhase::Preparing {
                self.finalize(a).detach();
            }
            return;
        }
        if a.phase.get() != RunPhase::Walking {
            return;
        }
        let forced: Vec<String> = a.forced.borrow().iter().cloned().collect();
        for id in forced {
            if a.is_pending(&id) && a.forced_this_pass(&id) {
                self.start_block(a, &id, None);
            }
        }
        if a.run.borrow().test_node_only == Some(true) {
            if idle() {
                self.apply_edges(a, &a.test_node_edge_states());
                self.finalize(a).detach();
            }
            return;
        }
        let readiness = compute_readiness(&*a.def, &a.readiness_state());
        let now = self.now_iso();
        let mut changed = false;
        for id in &readiness.skip {
            if !a.is_pending(id) {
                continue;
            }
            a.with_block(id, |block| {
                block.status = WorkflowBlockStatus::Skipped;
                block.ended_at = Some(now.clone());
            });
            // Loops: an earlier pass's output is no longer what `nodes.<Name>` reads (the pass is skipped).
            a.outputs.borrow_mut().shift_remove(id);
            self.mark_dirty(a, Some(id));
            changed = true;
        }
        self.apply_edges(a, &readiness.edge_states);
        let to_start: Vec<String> = readiness.ready.into_iter().filter(|id| a.is_pending(id)).collect();
        // gates: a parked run about to work again while the run cap is full is held (still parked) until the queue admits it: `pump` releases
        // it and walks it again.
        let types: Vec<Option<WorkflowNodeType>> = to_start.iter().map(|id| a.nodes.get(id).map(|node| node.node_type())).collect();
        if !to_start.is_empty() && (a.held.get() || self.parking.must_hold(a, Some(&types))) {
            if !a.held.get() {
                self.parking.hold(a);
            }
            if changed {
                self.save(a, false).detach();
            }
            return;
        }
        for id in &to_start {
            self.start_block(a, id, None);
        }
        if idle() {
            self.finalize(a).detach();
            return;
        }
        self.parking.refresh(a);
        if changed {
            self.save(a, false).detach();
        }
    }

    /// Mark the triggers that did not fire as skipped (idempotent).
    fn apply_initial_forcing(self: &Rc<Self>, a: &Rc<ActiveRun>) {
        let now = self.now_iso();
        for id in &a.order {
            let trigger = a.nodes.get(id).is_some_and(|node| is_trigger_type(node.node_type()));
            if !trigger || a.forced.borrow().contains(id) || a.block_status(id) != Some(WorkflowBlockStatus::Pending) {
                continue;
            }
            a.with_block(id, |block| {
                block.status = WorkflowBlockStatus::Skipped;
                block.ended_at = Some(now.clone());
            });
            self.mark_dirty(a, Some(id));
        }
    }

    async fn resolve_project(&self, path: &str) -> Option<ProjectContext> {
        self.opts.services.projects.resolve_existing(path).await.ok().flatten()
    }

    /// Resolves or creates the run's project, or ends the run. What fails here is the run's error, so (unlike TS) nothing is left to throw.
    async fn prepare_project(self: &Rc<Self>, a: &Rc<ActiveRun>) {
        let missing = |error: String| Ending { error_kind: Some(WorkflowRunErrorKind::ProjectMissing), ..Ending::failed(error) };
        let projects = &self.opts.services.projects;
        let (run_id, project_path, leftover) = {
            let run = a.run.borrow();
            (run.id.clone(), run.project_path.clone(), run.temp_project.clone())
        };
        if let Some(project_path) = project_path {
            let Some(resolved) = self.resolve_project(&project_path).await else {
                self.fail_run(a, missing(format!("The project {project_path} no longer exists.")));
                return;
            };
            a.project.replace(Some(ProjectContext { temp: leftover.is_some(), ..resolved }));
            return;
        }
        let (workspace, declared) = match &a.def.project {
            WorkflowProject::Existing { project_path, .. } => {
                let Some(resolved) = self.resolve_project(project_path).await else {
                    self.fail_run(a, missing(format!("The project {project_path} does not exist.")));
                    return;
                };
                a.run.borrow_mut().project_path = Some(resolved.path.clone());
                a.project.replace(Some(resolved));
                self.mark_dirty(a, None);
                return;
            }
            WorkflowProject::Temp { workspace, source, .. } => (workspace.as_str(), source.clone()),
            WorkflowProject::Other(project) if project["kind"] == "existing" => {
                let path = project.get("projectPath").map_or("undefined".to_owned(), json::string);
                self.fail_run(a, missing(format!("The project {path} does not exist.")));
                return;
            }
            // Every other kind reads as a temporary project.
            WorkflowProject::Other(project) => {
                let source = project.get("source").and_then(|source| json::from_ref::<WorkflowProjectSource>(source).ok());
                let read = match (project["workspace"].as_str(), source) {
                    (_, None) => Err("Cannot read properties of undefined (reading 'kind')"),
                    (None, _) => Err("The \"path\" argument must be of type string. Received undefined"),
                    (Some(workspace), Some(source)) => Ok((workspace, source)),
                };
                match read {
                    Ok(read) => read,
                    Err(error) => {
                        self.fail_run(a, Ending::failed(format!("Could not prepare the project: {error}")));
                        return;
                    }
                }
            }
        };
        let short_id: String = run_id.chars().filter(char::is_ascii_alphanumeric).take(8).collect();
        let name = format!("wf-{}-{short_id}", slugify(&a.def.name));
        let source = match declared {
            WorkflowProjectSource::Clone { url, r#ref, .. } => TempProjectSource::Clone { url, r#ref: a.git_ref().or(r#ref) },
            WorkflowProjectSource::Empty { .. } | WorkflowProjectSource::Other(_) => TempProjectSource::Empty,
        };
        // A creation a restart cut short left its directory (maybe half cloned): remove it first.
        if let Some(leftover) = leftover.filter(|leftover| leftover.pending == Some(true) && !leftover.deleted) {
            if let Err(error) = projects.delete_project(&leftover.path).await {
                let meta = json!({ "runId": run_id, "path": leftover.path, "error": error.message() });
                self.logger().warn("workflow temp project leftover could not be removed", meta);
            }
            if !self.alive(a) {
                return;
            }
        }
        // On disk BEFORE the creation: a restart in between finds the directory and cleans it up.
        let path = projects.temp_path_for(workspace, &name);
        a.run.borrow_mut().temp_project =
            Some(WorkflowRunTempProject { path: path.clone(), deleted: false, pending: Some(true), ..Default::default() });
        self.mark_dirty(a, None);
        let unrecorded = self.save(a, false).await;
        if !self.alive(a) {
            return;
        }
        let created = match unrecorded {
            Some(detail) => Err(Error::new(format!("the run could not be saved: {detail}"))),
            None => self.create_temp_project(a, &path, workspace, &name, source).await,
        };
        let created = match created {
            Ok(created) => created,
            Err(error) => {
                if !self.alive(a) {
                    return;
                }
                // A failed clone can leave a partial directory behind.
                self.discard_project(a, &path).await;
                let error = a.redactor().text(error.message());
                self.fail_run(a, Ending::failed(format!("Could not create the temporary project: {error}")));
                return;
            }
        };
        if self.stopped.get() {
            return; // the pending marker on disk: the next engine removes the directory.
        }
        if !self.alive(a) || a.ending.borrow().is_some() {
            // The run ended while the project was being made: nothing will use it.
            self.discard_project(a, &created.path).await;
            return;
        }
        {
            let mut run = a.run.borrow_mut();
            run.project_path = Some(created.path.clone());
            run.temp_project = Some(WorkflowRunTempProject { path: created.path.clone(), deleted: false, ..Default::default() });
        }
        a.project.replace(Some(ProjectContext { temp: true, ..created }));
        self.mark_dirty(a, None);
        self.save(a, false).await;
    }

    async fn create_temp_project(
        &self,
        a: &Rc<ActiveRun>,
        path: &str,
        workspace: &str,
        name: &str,
        source: TempProjectSource,
    ) -> Result<ProjectContext> {
        let projects = &self.opts.services.projects;
        let input = CreateTempProject { workspace: workspace.to_owned(), name: name.to_owned(), source };
        let error = match projects.create_temp(input.clone()).await {
            Ok(created) => return Ok(created),
            Err(error) => error,
        };
        // A pull request's head may be a commit the clone cannot resolve by its id (Bitbucket Cloud reports 12-character heads): try once more
        // at the PR's source branch.
        let fallback = a.pr_branch_fallback(&input.source).filter(|_| self.alive(a) && a.ending.borrow().is_none());
        let Some(source) = fallback else { return Err(error) };
        let meta = json!({ "runId": a.id(), "error": error.message() });
        self.logger().info("workflow temp clone at the PR head failed; retrying at its branch", meta);
        let _ = projects.delete_project(path).await;
        if !self.alive(a) {
            return Err(error);
        }
        projects.create_temp(CreateTempProject { source, ..input }).await
    }

    async fn discard_project(self: &Rc<Self>, a: &Rc<ActiveRun>, path: &str) {
        let mut temp = WorkflowRunTempProject { path: path.to_owned(), deleted: true, ..Default::default() };
        if let Err(error) = self.opts.services.projects.delete_project(path).await {
            let meta = json!({ "runId": a.id(), "path": path, "error": error.message() });
            self.logger().warn("workflow temp project delete failed", meta);
            temp.deleted = false;
            temp.delete_after = Some(self.now_iso());
        }
        a.run.borrow_mut().temp_project = Some(temp);
        self.mark_dirty(a, None);
    }

    /// Loops: a pass a reset stopped whose stopping the restart cut short (its `interrupted_from` still set): its agent turn, process or child
    /// run may still be going. Its executor resumes it once more under an aborted signal, against the archived pass (never the block's new
    /// pass), which stops it the way a cancel does; the block's next pass waits until then (it is in flight).
    fn resume_interruptions(self: &Rc<Self>, a: &Rc<ActiveRun>) {
        let pending = pending_interruptions(&a.run.borrow());
        for PendingInterruption { node_id, pass } in pending {
            // Storage-keyed paths (an attempt dir, a child-run id) ride the wait itself, so the archived pass's attempt base is not needed to
            // stop it.
            let Some(waiting_on) = pass.interrupted_from.clone() else { continue };
            if let Some((wait, _)) = is_loop_limit_wait(Some(&waiting_on)) {
                // A loop-limit gate's question a reset made moot: nothing runs; its gate is cancelled.
                self.gate_host.cancel(&a.id(), &wait.gate_id);
                a.settle_interrupted(&node_id);
                self.mark_dirty(a, Some(&node_id));
                self.save(a, false).detach();
                continue;
            }
            let Some(node) = a.nodes.get(&node_id).cloned() else { continue };
            if !a.in_flight.borrow_mut().insert(node_id.clone()) {
                continue;
            }
            let archived = Rc::new(OwnedBlock::new(node.clone()));
            archived.supersede(archived_state(&node, pass.pass, waiting_on.clone()));
            let (engine, a) = (self.clone(), a.clone());
            rt::spawn(async move {
                engine.stop_wait(&a, &archived, waiting_on).await;
                turn().await;
                a.in_flight.borrow_mut().shift_remove(&node_id);
                engine.release_slot(&a, &node_id);
                if engine.alive(&a) && !engine.stopping.get() {
                    // The block's current state (a later reset may have replaced it, passes and all).
                    a.settle_interrupted(&node_id);
                    engine.mark_dirty(&a, Some(&node_id));
                    engine.save(&a, false).detach();
                    engine.step(&a);
                }
            })
            .detach();
        }
    }

    /// gates: a Gate block's waiting record that neither a block's WaitingOn nor a loop's interrupted pass names, written ahead of its wait by an
    /// older daemon that then crashed or stopped. Nobody waits on it (its block re-runs and opens its own), so it is cancelled: never counted,
    /// listed or decided. Engine-internal gates (a loop limit's) are named by their WaitingOn before they exist.
    fn cancel_orphan_gates(&self, a: &ActiveRun) {
        let orphans: Vec<String> = {
            let run = a.run.borrow();
            let Some(gates) = &run.gates else { return };
            let mut named: HashSet<&str> = HashSet::new();
            for block in run.blocks.values() {
                let passes = block.passes.iter().flatten().filter_map(|pass| pass.interrupted_from.as_ref());
                named.extend(block.waiting_on.iter().chain(passes).filter_map(WaitingOn::as_gate).map(|wait| wait.gate_id.as_str()));
            }
            let orphan = |gate: &&WorkflowGateState| {
                gate.source == WorkflowGateSource::Gate && is_gate_waiting(gate) && !named.contains(gate.gate_id.as_str())
            };
            gates.values().filter(orphan).map(|gate| gate.gate_id.clone()).collect()
        };
        for gate_id in orphans {
            self.gate_host.cancel(&a.id(), &gate_id);
        }
    }

    fn resume_blocks(self: &Rc<Self>, a: &Rc<ActiveRun>) {
        let now = self.now_iso();
        for (id, node) in a.order.iter().filter_map(|id| Some((id, a.nodes.get(id)?))) {
            let state = a.run.borrow().blocks.get(id).map(|block| (block.status, block.attempt, block.waiting_on.clone()));
            let Some((status, attempt, waiting_on)) = state else { continue };
            if status == WorkflowBlockStatus::Queued && waiting_on.is_none() {
                a.with_block(id, |block| block.status = WorkflowBlockStatus::Pending);
                continue;
            }
            if !matches!(status, WorkflowBlockStatus::Running | WorkflowBlockStatus::Waiting | WorkflowBlockStatus::Queued) {
                continue;
            }
            if waiting_on.is_some() {
                self.start_block(a, id, waiting_on);
                continue;
            }
            let safe = SAFE_TO_RERUN.contains(&node.node_type());
            if safe || attempt < max_tries_of(node) {
                a.with_block(id, |block| {
                    if safe {
                        block.attempt = (block.attempt - 1).max(0);
                    }
                    block.status = WorkflowBlockStatus::Pending;
                });
                a.in_flight.borrow_mut().insert(id.clone());
                rt::spawn(self.clone().execute_block(a.clone(), node.clone(), None)).detach();
                continue;
            }
            self.interrupt_block(a, node, "The daemon restarted while this block was running.", now.clone());
        }
    }

    /// A resumed run that ended before its walk (its project is gone, it was cancelled): what its blocks wait on is stopped (`attempt_loop`, the
    /// run's signal being aborted), then it finalizes.
    fn stop_resumed(self: &Rc<Self>, a: &Rc<ActiveRun>) {
        self.resume_interruptions(a);
        for id in &a.order {
            let state = a.run.borrow().blocks.get(id).map(|block| (block.status, block.waiting_on.clone()));
            let Some((status, waiting_on)) = state else { continue };
            // A loop-limit gate has nothing at work: it is cancelled with the run's other gates.
            if is_finished_block_status(status) || waiting_on.is_none() || is_loop_limit_wait(waiting_on.as_ref()).is_some() {
                continue;
            }
            self.start_block(a, id, waiting_on);
        }
    }

    async fn start_walk(self: Rc<Self>, a: Rc<ActiveRun>, resuming: bool) {
        a.phase.set(RunPhase::Preparing);
        self.prepare_project(&a).await;
        // Never within the pump that began this run.
        turn().await;
        if !self.alive(&a) {
            return;
        }
        a.phase.set(RunPhase::Walking);
        if a.ending.borrow().is_some() || a.project.borrow().is_none() {
            if a.ending.borrow().is_none() {
                self.fail_run(&a, Ending::failed("The project could not be prepared."));
            }
            if resuming {
                self.stop_resumed(&a);
            }
            self.step(&a);
            return;
        }
        // gates: the run timeout, parked time excluded (gates/parking.rs arms and re-arms it).
        self.parking.start(&a);
        a.compute_forced();
        self.apply_initial_forcing(&a);
        if resuming {
            self.cancel_orphan_gates(&a);
            self.resume_interruptions(&a);
            self.resume_blocks(&a);
        }
        self.mark_dirty(&a, None);
        self.save(&a, false).detach();
        self.step(&a);
    }

    fn abort_run(self: &Rc<Self>, a: &Rc<ActiveRun>) {
        a.abort.abort();
        let children: Vec<String> = a.children.borrow().iter().cloned().collect();
        for child_id in children {
            self.cancel_run(&child_id).detach();
        }
        if a.grace_armed.replace(true) {
            return;
        }
        let until = Date::new(self.opts.clock.now().get_time() + DEFAULT_ENGINE_LIMITS.ending_grace_ms as f64);
        let grace = sleep_until(&self.opts.clock, until, &a.lifetime.signal());
        let (engine, a) = (self.clone(), a.clone());
        rt::spawn(async move {
            if grace.await && engine.alive(&a) && a.phase.get() != RunPhase::Preparing {
                let blocks: Vec<String> = a.in_flight.borrow().iter().cloned().collect();
                engine.logger().warn("workflow run blocks ignored their abort; finalizing", json!({ "runId": a.id(), "blocks": blocks }));
                engine.finalize(&a).detach();
            }
        })
        .detach();
    }

    // Finalizing

    /// Ends the run from this call on, awaited or not; only the first call does.
    fn finalize(self: &Rc<Self>, a: &Rc<ActiveRun>) -> Promise<()> {
        if self.stopped.get() || a.finished.replace(true) {
            return Promise::resolved(());
        }
        rt::spawn(self.clone().finalize_run(a.clone()))
    }

    async fn finalize_run(self: Rc<Self>, a: Rc<ActiveRun>) {
        let run_id = a.id();
        let ending = a.ending.borrow().clone();
        a.lifetime.abort();
        if ending.is_some() {
            a.abort.abort();
        }
        let now_date = self.opts.clock.now();
        let now = iso(now_date);
        let status = ending.as_ref().map_or(WorkflowRunStatus::Succeeded, |ending| ending.status);
        {
            let mut run = a.run.borrow_mut();
            for (id, block) in run.blocks.iter_mut().filter(|(_, block)| !is_finished_block_status(block.status)) {
                block.status = if ending.is_some() { WorkflowBlockStatus::Cancelled } else { WorkflowBlockStatus::Skipped };
                block.ended_at = Some(now.clone());
                clear_wait(block);
                block.note_keys(&[]);
                a.outputs.borrow_mut().shift_remove(id);
                a.dirty.borrow_mut().insert(id.clone());
            }
        }
        a.release_slots();
        // gates: its waiting gates end with it (cancelled), its parked stretch closes.
        self.gate_host.cancel_all(&run_id);
        self.parking.finish(&a);

        let keep_days = a.def.settings.keep_failed_temp_days;
        let kept = {
            let mut run = a.run.borrow_mut();
            // The final output: the Stop's value, else the last succeeded block's in topological order.
            let final_node_id = ending.as_ref().and_then(|ending| ending.final_output_node_id.clone()).or_else(|| {
                let succeeded = |id: &String| run.blocks.get(id).filter(|block| block.status == WorkflowBlockStatus::Succeeded);
                if status != WorkflowRunStatus::Succeeded {
                    None
                } else if run.test_node_only == Some(true) {
                    // A single-block test's result is the tested block's, never a seeded upstream block's.
                    run.from_node_id.clone().filter(|id| succeeded(id).is_some())
                } else {
                    a.order.iter().rev().find(|id| succeeded(id).is_some_and(|block| block.output.is_some())).cloned()
                }
            });
            if let Some(id) = final_node_id {
                if let Some(output) = run.blocks.get(&id).map(|block| block.output.clone()) {
                    run.final_output = output;
                    run.final_output_node_id = Some(id);
                }
            }
            run.status = status;
            run.ended_at = Some(now.clone());
            let started_at = date::parse(run.started_at.as_ref().unwrap_or(&run.queued_at));
            run.duration_ms = Some((date::parse(&now) - started_at).max(0.0) as i64);
            if let Some(error) = ending.as_ref().and_then(|ending| ending.error.as_ref()) {
                run.error = Some(a.redactor().text(error));
            } else if status == WorkflowRunStatus::Cancelled {
                run.error = Some("Cancelled.".into());
            }
            if let Some(kind) = ending.as_ref().and_then(|ending| ending.error_kind.clone()) {
                run.error_kind = Some(kind);
            }
            run.current = None;
            run.queued_for = None;
            run.temp_project.as_mut().filter(|temp| !temp.deleted).map(|temp| {
                temp.pending = None;
                temp.path.clone()
            })
        };
        a.summary_dirty.set(true);

        // Temporary project: gone on success; kept `keep_failed_temp_days` otherwise. A run of a workflow that was deleted keeps
        // nothing: its run record goes with it, and with the record the only thing that would ever sweep the project.
        if let Some(path) = kept {
            let done = matches!(status, WorkflowRunStatus::Succeeded | WorkflowRunStatus::Stopped);
            if done || keep_days <= 0 || a.no_persist.get() {
                // Due now BEFORE the await: an engine stopped meanwhile persists this state, and the sweeper then deletes what this delete did
                // not get to.
                a.with_temp_project(|temp| temp.delete_after = Some(self.now_iso()));
                match self.opts.services.projects.delete_project(&path).await {
                    Ok(()) => a.with_temp_project(|temp| {
                        temp.deleted = true;
                        temp.delete_after = None;
                    }),
                    Err(error) => {
                        let meta = json!({ "runId": run_id, "path": path, "error": error.message() });
                        self.logger().warn("workflow temp project delete failed", meta);
                    }
                }
            } else {
                let until = Date::new(now_date.get_time() + keep_days as f64 * DAY_MS);
                a.with_temp_project(|temp| temp.delete_after = Some(iso(until)));
            }
        }

        if self.stopped.get() {
            return;
        }
        let mut event = json!({ "type": "run.finished", "status": status.as_str() });
        if let (Some(event), Some(error)) = (event.as_object_mut(), a.run.borrow().error.clone()) {
            event.insert("error".into(), error.into());
        }
        self.append_event(&a, event);
        self.save(&a, true).await;
        // Never within the step or the deletion that ended this run.
        turn().await;
        Self::cancel_publish_timer(&a);
        self.publish_update(&a);
        let (summary, workflow_id) = {
            let run = a.run.borrow();
            (to_run_summary(&run), run.workflow_id.clone())
        };
        self.emit(WorkflowsEventType::WorkflowRunFinished, json!({ "run": json::to_value(&summary) }));
        self.active.borrow_mut().shift_remove(&run_id);
        self.emit_upserted(&workflow_id);
        if let Some(notifier) = self.opts.notifier.as_ref().filter(|_| !a.no_persist.get()) {
            let workflow = self.opts.store.get(&workflow_id).unwrap_or_else(|| a.def.clone());
            notifier.run_finished(&summary, &workflow);
        }
        let result = a.result();
        for waiter in a.waiters.take() {
            waiter.resolve(result.clone());
        }
        self.pump();
    }

    // Queue and admission

    fn begin(self: &Rc<Self>, a: &Rc<ActiveRun>, resuming: bool) {
        a.phase.set(RunPhase::Preparing);
        if !resuming {
            let now = self.now_iso();
            let workflow_id = {
                let mut run = a.run.borrow_mut();
                run.status = WorkflowRunStatus::Running;
                run.started_at = Some(now);
                run.queued_for = None;
                run.skip_detail = None;
                run.workflow_id.clone()
            };
            self.append_event(a, json!({ "type": "run.started" }));
            self.mark_dirty(a, None);
            self.save(a, false).detach();
            self.emit_upserted(&workflow_id);
        }
        rt::spawn(self.clone().start_walk(a.clone(), resuming)).detach();
    }

    fn pump(self: &Rc<Self>) {
        if self.stopped.get() {
            return;
        }
        // gates: held (parked) runs were admitted before: they go first.
        self.parking.release_held();
        let mut queued: Vec<Rc<ActiveRun>> = self.active_runs();
        queued.retain(|a| a.phase.get() == RunPhase::Queued && !a.finished.get());
        sort::sort_by(&mut queued, |x: &Rc<ActiveRun>, y| {
            let (x, y) = (x.run.borrow(), y.run.borrow());
            str16::compare(&x.queued_at, &y.queued_at).then_with(|| str16::compare(&x.id, &y.id))
        });
        let mut running = self.active_runs().iter().filter(|a| a.counts_toward_cap()).count();
        for a in queued {
            let (depth, queued_for, workflow_id) = {
                let run = a.run.borrow();
                (run.depth, run.queued_for, run.workflow_id.clone())
            };
            if depth > 0 {
                self.begin(&a, false);
                continue;
            }
            if queued_for == Some(QueuedFor::Overlap) {
                let blocked = |o: &Rc<ActiveRun>| !Rc::ptr_eq(o, &a) && !o.finished.get() && o.run.borrow().workflow_id == workflow_id;
                if self.active_runs().iter().any(blocked) {
                    continue;
                }
            }
            if running >= DEFAULT_ENGINE_LIMITS.max_concurrent_runs {
                if queued_for != Some(QueuedFor::Capacity) {
                    a.run.borrow_mut().queued_for = Some(QueuedFor::Capacity);
                    self.mark_dirty(&a, None);
                    self.save(&a, false).detach();
                }
                continue;
            }
            running += 1;
            self.begin(&a, false);
        }
    }

    /// The secrets a run redacts: its own, plus every run's above it. A parent can render `{{secrets.X}}` into a child's input, and the child
    /// must redact that value too.
    fn chain_secrets(&self, own: &IndexMap<String, String>, parent_run_id: Option<&str>) -> IndexMap<String, String> {
        let mut union = own.clone();
        let mut seen = HashSet::new();
        let mut cursor = parent_run_id.and_then(|id| self.active_run(id));
        while let Some(above) = cursor.filter(|above| seen.insert(above.id())) {
            add_parent_secrets(&mut union, &above.redact_secrets.borrow());
            cursor = above.parent_run_id().and_then(|id| self.active_run(&id));
        }
        union
    }

    /// Records a run that never executes; the store's failure is only logged.
    async fn record_stub(&self, workflow: &Rc<Workflow>, spec: &RunSpec, status: WorkflowRunStatus, detail: StubDetail, run_id: String) -> String {
        let now = self.now_iso();
        let redactor = create_redactor(&self.opts.secrets.resolve(&workflow.id));
        let mut run = base_run(workflow, &run_id, spec, &now, &*redactor);
        run.status = status;
        run.ended_at = Some(now);
        run.duration_ms = Some(0);
        run.skip_reason = detail.skip_reason;
        run.skip_detail = detail.skip_detail.map(|detail| redactor.text(&detail));
        run.error = detail.error.map(|error| redactor.text(&error));
        if !self.stopped.get() {
            if let Err(error) = self.opts.run_store.create(&run).await {
                self.logger().error("workflow run stub create failed", json!({ "runId": run_id, "error": error.message() }));
            }
        }
        let summary = to_run_summary(&run);
        self.emit(WorkflowsEventType::WorkflowRunFinished, json!({ "run": json::to_value(&summary) }));
        self.emit_upserted(&workflow.id);
        if let Some(notifier) = self.opts.notifier.as_ref().filter(|_| status == WorkflowRunStatus::Failed) {
            notifier.run_finished(&summary, workflow);
        }
        run_id
    }

    /// `None`: the block's output cannot be reused.
    async fn seed_from_block(&self, run_id: &str, block: &PersistedBlockState, node_id: &str, redactor: &dyn SecretRedactor) -> Result<Option<Seed>> {
        let whole = self.read_whole_output(block.output.clone(), block.output_file.as_deref()).await;
        let prepared = self.prepare_output(run_id, node_id, block.attempt.max(1), whole, redactor).await?;
        let Ok(prepared) = prepared else { return Ok(None) };
        Ok(Some(Seed {
            prepared,
            status: block.status,
            attempt: block.attempt,
            handle: block.handle.clone(),
            error: block.error.clone(),
            started_at: block.started_at.clone(),
            ended_at: block.ended_at.clone(),
            pinned: None,
        }))
    }

    /// Outputs a partial (`from_node_id`) or retry run starts from, keyed by node id.
    async fn build_seeds(
        &self,
        workflow: &Rc<Workflow>,
        spec: &RunSpec,
        run_id: &str,
        redactor: &dyn SecretRedactor,
    ) -> Result<IndexMap<String, Seed>> {
        let mut seeds = IndexMap::new();
        if spec.fresh_retry {
            return Ok(seeds);
        }
        let run_store = &self.opts.run_store;
        let nodes = executable_nodes(&**workflow);
        let order = topological_order(&**workflow).unwrap_or_else(|| nodes.iter().map(|node| node.id.clone()).collect());
        let by_id: IndexMap<&str, &WorkflowNode> = nodes.into_iter().map(|node| (node.id.as_str(), node)).collect();

        let Some(from_node_id) = &spec.from_node_id else {
            let Some(retry_of) = &spec.retry_of else { return Ok(seeds) };
            let Some(source) = run_store.load(retry_of).await? else { return Ok(seeds) };
            let mut seedable: IndexSet<&String> = IndexSet::new();
            for id in &order {
                let (Some(node), Some(block)) = (by_id.get(id.as_str()), source.blocks.get(id)) else { continue };
                if block.status != WorkflowBlockStatus::Succeeded || block.r#type != node.node_type() {
                    continue;
                }
                // gates: a retry asks every gate again (its decision is never reused).
                if node.node_type() == WorkflowNodeType::Gate {
                    continue;
                }
                // Loops: seeded from the latest pass, along forward edges only (the loop counters start at 0), and never a block that
                // ended on a loop handle: its loop decides again.
                if loop_edge_taken(workflow, id, block.handle.as_deref()).is_some() {
                    continue;
                }
                let mut preds =
                    workflow.edges.iter().filter(|edge| edge.target == *id && by_id.contains_key(edge.source.as_str()) && !is_loop_edge(*edge));
                if preds.all(|edge| seedable.contains(&edge.source)) {
                    seedable.insert(id);
                }
            }
            for id in seedable {
                let Some(block) = source.blocks.get(id) else { continue };
                if let Some(seed) = self.seed_from_block(run_id, block, id, redactor).await? {
                    seeds.insert(id.clone(), seed);
                }
            }
            return Ok(seeds);
        };

        let executed = spec.executed(workflow, from_node_id);
        // A single-block test seeds only what the tested block reads: its upstream. Its downstream (and every unrelated branch) stays skipped: a
        // stale earlier result there would read as this test's.
        let upstream = spec.test_node_only.then(|| upstream_of(&**workflow, from_node_id));
        // "Run from here" of a given run: the upstream outputs are that run's, as they were.
        let pinned = workflow.pinned.as_ref().filter(|_| spec.retry_of.is_none());
        let mut from_runs = Vec::new();
        for id in order.iter().filter(|id| !executed.contains(*id) && upstream.as_ref().is_none_or(|upstream| upstream.contains(*id))) {
            let Some(node) = by_id.get(id.as_str()).copied() else { continue };
            let pin = pinned.and_then(|pinned| pinned.get(id)).and_then(|pin| Some((pin, pinned_handle(node, pin)?)));
            if let Some((pin, handle)) = pin {
                if let Ok(prepared) = self.prepare_output(run_id, id, 1, Some(pin.clone()), redactor).await? {
                    let seed = Seed {
                        prepared,
                        status: WorkflowBlockStatus::Succeeded,
                        attempt: 0,
                        handle: Some(handle),
                        error: None,
                        started_at: None,
                        ended_at: None,
                        pinned: Some(true),
                    };
                    seeds.insert(id.clone(), seed);
                    continue;
                }
            }
            from_runs.push((id, node.node_type()));
        }
        if from_runs.is_empty() {
            return Ok(seeds);
        }
        let mut loaded: Vec<PersistedRun> = Vec::new();
        if let Some(retry_of) = &spec.retry_of {
            loaded.extend(run_store.load(retry_of).await.ok().flatten());
        } else {
            let opts = ListRunsOptions { before: None, limit: DEFAULT_ENGINE_LIMITS.seed_search_runs };
            let recent = run_store.list_for_workflow(&workflow.id, opts).await;
            for summary in recent.map(|recent| recent.runs).unwrap_or_default() {
                if !is_run_active(summary.status) {
                    loaded.extend(run_store.load(&summary.id).await.ok().flatten());
                }
            }
        }
        for (id, r#type) in from_runs {
            for run in &loaded {
                let Some(block) = run.blocks.get(id).filter(|block| block.r#type == r#type && succeeded_or_failed(block.status)) else { continue };
                if let Some(seed) = self.seed_from_block(run_id, block, id, redactor).await? {
                    seeds.insert(id.clone(), seed);
                    break;
                }
            }
        }
        Ok(seeds)
    }

    fn overlap_decision(&self, workflow: &Workflow) -> OverlapDecision {
        let mut mine = self.active_runs();
        mine.extend(self.reserving.borrow().values().cloned());
        mine.retain(|a| !a.finished.get() && a.run.borrow().workflow_id == workflow.id);
        if mine.is_empty() {
            return OverlapDecision::Start;
        }
        match workflow.settings.overlap {
            WorkflowOverlap::Queue if !mine.iter().any(|a| a.run.borrow().queued_for == Some(QueuedFor::Overlap)) => OverlapDecision::Queue,
            WorkflowOverlap::Parallel if (mine.len() as i64) < workflow.settings.max_concurrent.max(1) => OverlapDecision::Start,
            _ => OverlapDecision::Skip,
        }
    }

    /// Every sub-workflow `workflow` reaches through its Run workflow blocks (recursively, each once, to the depth cap), as stored NOW: what its
    /// runs will run. `None` when it has none.
    fn freeze_sub_workflows(&self, workflow: &Workflow) -> Option<IndexMap<String, Rc<Workflow>>> {
        let mut frozen: IndexMap<String, Rc<Workflow>> = IndexMap::new();
        let mut frontier = child_ids(workflow);
        if frontier.is_empty() {
            return None;
        }
        for _depth in 0..DEFAULT_ENGINE_LIMITS.max_sub_workflow_depth {
            for id in std::mem::take(&mut frontier) {
                if id == workflow.id || frozen.contains_key(&id) {
                    continue;
                }
                // A missing child fails its block when it is reached, as before.
                let Some(child) = self.opts.store.get(&id) else { continue };
                frontier.extend(child_ids(&child));
                // Pinned test data is only ever used by a top-level test run: a child never reads it.
                let definition = if child.pinned.is_some() { Rc::new(Workflow { pinned: None, ..(*child).clone() }) } else { child };
                frozen.insert(id, definition);
            }
        }
        Some(frozen)
    }

    /// Records a run and queues it, from this call on, awaited or not.
    fn launch(self: &Rc<Self>, workflow: Rc<Workflow>, spec: RunSpec) -> Promise<Result<RunWorkflowResponse>> {
        rt::spawn(self.clone().launch_run(workflow, spec))
    }

    async fn launch_run(self: Rc<Self>, workflow: Rc<Workflow>, spec: RunSpec) -> Result<RunWorkflowResponse> {
        if self.stopped.get() || self.stopping.get() {
            return Err(refusal(503, WorkflowErrorCode::EngineUnavailable, "The workflow engine is stopping."));
        }
        let run_id = spec.run_id.clone().unwrap_or_else(|| (self.opts.mint_id)());
        // A given id (a child's, bound to its attempt) is never started twice.
        if spec.run_id.is_some() && self.holds(&run_id) {
            return Err(ChildRunUnknownError::new(format!("A run with id \"{run_id}\" is already being started.")).into());
        }
        let secrets = self.opts.secrets.resolve(&workflow.id);
        let redact_secrets = self.chain_secrets(&own_redact_secrets(&workflow, &secrets, None), spec.parent_run_id.as_deref());
        let redactor = create_redactor(&redact_secrets);
        let mut seeds = self.build_seeds(&workflow, &spec, &run_id, &*redactor).await?;

        // The seeds were read across awaits: a workflow deleted meanwhile starts nothing.
        self.workflow(&workflow.id)?;

        // From here to the insertion in `active` (the record's creation aside, while the run is `reserving`) nothing waits: the overlap decision
        // and the registration are atomic.
        let mut queued_for = None;
        let mut skip_detail = None;
        if !spec.force && spec.depth == 0 {
            let decision = self.overlap_decision(&workflow);
            if decision != OverlapDecision::Start {
                // gates: a run held back by one that waits on a gate says so (never a silent skip).
                let mine = self.active_runs().into_iter().filter(|o| !o.finished.get() && o.run.borrow().workflow_id == workflow.id);
                let waiting = mine.map(|o| self.gate_host.waiting_gate_of(&o.id())).find_map(|gate| gate);
                skip_detail = waiting.map(|gate| format!("previous run is waiting on gate “{}”", gate.question));
            }
            if decision == OverlapDecision::Skip {
                let detail =
                    StubDetail { skip_reason: Some(WorkflowRunSkipReason::Overlap), skip_detail: skip_detail.clone(), ..Default::default() };
                self.record_stub(&workflow, &spec, WorkflowRunStatus::Skipped, detail, run_id).await;
                return Ok(RunWorkflowResponse { run_id: None, skipped: Some(WorkflowRunSkipReason::Overlap), skip_detail });
            }
            if decision == OverlapDecision::Queue {
                queued_for = Some(QueuedFor::Overlap);
            }
        }
        let now = self.now_iso();
        let mut run = base_run(&workflow, &run_id, &spec, &now, &*redactor);
        run.queued_for = queued_for;
        run.skip_detail = skip_detail.filter(|_| queued_for.is_some()).map(|detail| redactor.text(&detail));
        run.note_keys();
        // Sub-workflows are frozen when the top-level run starts; a child run carries that map on.
        run.sub_workflows = match &spec.sub_workflows {
            Some(frozen) => Some(frozen.clone()),
            None if spec.parent_run_id.is_none() => self.freeze_sub_workflows(&workflow),
            None => None,
        };
        run.parent_attempt = spec.parent_attempt;
        let a = Rc::new(ActiveRun::new(run, secrets, redact_secrets));
        let executed = spec.from_node_id.as_ref().map(|from| spec.executed(&workflow, from));
        for node in executable_nodes(&*workflow) {
            let mut block = new_block(node);
            if let Some(seed) = seeds.shift_remove(&node.id) {
                seed.apply(&a, &mut block);
            } else if executed.as_ref().is_some_and(|executed| !executed.contains(&node.id)) {
                block.status = WorkflowBlockStatus::Skipped;
                block.ended_at = Some(now.clone());
            }
            a.run.borrow_mut().blocks.insert(node.id.clone(), block);
        }
        // Reserved (the overlap decision counts it) but not active until its record exists: nothing may start, save or list a run whose run.json
        // was never created.
        self.reserving.borrow_mut().insert(run_id.clone(), a.clone());
        let record = a.run.borrow().clone();
        let created = self.opts.run_store.create(&record).await;
        self.reserving.borrow_mut().shift_remove(&run_id);
        if let Err(error) = created {
            let message = format!("Could not record the run: {}", error.message());
            return Err(refusal(503, WorkflowErrorCode::WorkflowsUnavailable, message));
        }
        if a.no_persist.get() {
            // Its workflow was deleted while the record was being created: it never starts, here or after a restart (a record the deletion
            // already took is not written again).
            let mut record = record;
            record.status = WorkflowRunStatus::Cancelled;
            record.ended_at = Some(self.now_iso());
            record.duration_ms = Some(0);
            record.error = Some("Cancelled.".into());
            record.queued_for = None;
            if let Err(error) = self.opts.run_store.save(&record).await {
                self.logger().error("workflow run save failed", json!({ "runId": run_id, "error": error.message() }));
            }
            return Err(workflow_gone(&workflow.id));
        }
        self.active.borrow_mut().insert(run_id.clone(), a.clone());
        self.emit(WorkflowsEventType::WorkflowRunStarted, json!({ "run": json::to_value(&to_run_summary(&record)) }));
        self.emit_upserted(&workflow.id);
        self.pump();
        // Read now: a run the pump has just started is held back by nothing.
        let skip_detail = a.run.borrow().skip_detail.clone();
        Ok(RunWorkflowResponse { run_id: Some(run_id), skipped: None, skip_detail })
    }

    /// Held, or its record being created.
    fn holds(&self, run_id: &str) -> bool {
        self.active.borrow().contains_key(run_id) || self.reserving.borrow().contains_key(run_id)
    }

    // Sub-workflows

    async fn wait_for(&self, run_id: &str) -> Result<RunResult> {
        if let Some(a) = self.active_run(run_id) {
            let ended = Deferred::new();
            let result = ended.promise();
            a.waiters.borrow_mut().push(ended);
            return Ok(result.await);
        }
        let Some(run) = self.opts.run_store.load(run_id).await? else {
            return Err(refusal(404, WorkflowErrorCode::RunNotFound, format!("No run with id \"{run_id}\".")));
        };
        if is_run_active(run.status) {
            return Err(refusal(409, WorkflowErrorCode::RunNotActive, format!("Run \"{run_id}\" is not held by this engine.")));
        }
        let final_output = match run.final_output_node_id.as_ref().and_then(|id| run.blocks.get(id)) {
            Some(block) => self.read_whole_output(block.output.clone(), block.output_file.as_deref()).await,
            None => run.final_output.clone(),
        };
        Ok(RunResult { summary: to_run_summary(&run), final_output })
    }

    /// [`EngineServices::await_run`]: the run's end; `signal` cancels it.
    async fn await_run(self: Rc<Self>, run_id: &str, signal: &AbortSignal) -> Result<RunResult> {
        let (engine, id) = (self.clone(), run_id.to_owned());
        let on_abort = signal.on_abort(move |_| engine.cancel_run(&id).detach());
        if signal.aborted() {
            self.cancel_run(run_id).detach();
        }
        let ended = self.wait_for(run_id).await;
        signal.off(on_abort);
        ended
    }

    /// [`EngineServices::run_child`].
    async fn run_child(self: Rc<Self>, input: RunChildRequest) -> Result<StartedChildRun> {
        let depth = input.depth + 1;
        let max_depth = DEFAULT_ENGINE_LIMITS.max_sub_workflow_depth;
        if depth > max_depth {
            return Err(refusal(400, WorkflowErrorCode::LimitExceeded, format!("Sub-workflows nest at most {max_depth} deep.")));
        }
        let parent = self.active_run(&input.parent_run_id);
        // Cycle: the child's workflow must not be running above it.
        let mut cursor = parent.clone();
        let mut seen = HashSet::new();
        while let Some(above) = cursor.filter(|above| seen.insert(above.id())) {
            if above.run.borrow().workflow_id == input.workflow_id {
                let message = "A sub-workflow cannot run a workflow that is already running above it (a cycle).";
                return Err(refusal(400, WorkflowErrorCode::InvalidRequest, message));
            }
            cursor = above.parent_run_id().and_then(|id| self.active_run(&id));
        }
        let started = |run_id: String| {
            if let Some(parent) = &parent {
                parent.children.borrow_mut().insert(run_id.clone());
            }
            let (engine, id, signal) = (self.clone(), run_id.clone(), input.signal.clone());
            StartedChildRun { run_id, wait: rt::spawn(async move { engine.await_run(&id, &signal).await }) }
        };
        // One child per attempt: its id is bound to (parent run, block, attempt). One that exists (a resumed attempt asking again) is that
        // attempt's child: returned, never started twice.
        let bound_id = input.attempt.map(|attempt| child_run_id_for(&input.parent_run_id, &input.parent_node_id, attempt));
        if let Some(bound_id) = &bound_id {
            let held = self.holds(bound_id)
                || self.opts.run_store.exists(bound_id).await.map_err(|error| {
                    // Whether this attempt already started its child cannot be told: never a second one, and never a retryable validation
                    // failure.
                    let message = format!("Whether this attempt already started its sub-workflow could not be read: {}", error.message());
                    ChildRunUnknownError::new(message)
                })?;
            if held {
                // Still being recorded by a launch in flight: await_run needs it active, so this attempt is refused (interrupted, never
                // retried).
                if self.active_run(bound_id).is_none() && self.reserving.borrow().contains_key(bound_id) {
                    return Err(ChildRunUnknownError::new("This attempt's sub-workflow is still being started.").into());
                }
                return Ok(started(bound_id.clone()));
            }
        }
        // The definition frozen when the top-level run started (what its approval showed), never a later edit; a run recorded before freezing
        // existed (no map) reads the current one.
        let frozen = parent.as_ref().and_then(|parent| parent.run.borrow().sub_workflows.clone());
        let id = &input.workflow_id;
        let workflow = match &frozen {
            Some(frozen) => frozen.get(id).cloned(),
            None => self.opts.store.get(id),
        };
        let Some(workflow) = workflow else {
            let message = if frozen.is_some() {
                format!("No workflow with id \"{id}\" existed when this run started.")
            } else {
                format!("No workflow with id \"{id}\".")
            };
            return Err(refusal(404, WorkflowErrorCode::WorkflowNotFound, message));
        };
        // Deleted since: its runs (and their history) went with it: never start one under a gone id.
        if frozen.is_some() && self.opts.store.get(id).is_none() {
            let message = format!("The sub-workflow \"{}\" was deleted after this run started.", workflow.name);
            return Err(refusal(404, WorkflowErrorCode::WorkflowNotFound, message));
        }
        valid(&workflow, &format!("The sub-workflow \"{}\"", workflow.name))?;
        let test = parent.as_ref().is_some_and(|parent| parent.run.borrow().test);
        // The child's declared inputs: the value must fit them, defaults applied. A test run's child, like a test run, does
        // not need every required input.
        let mut child_input = input.input.clone();
        if let Some(declared) = workflow_run_inputs(&workflow.nodes, None) {
            let validate = |input: &Value| {
                validate_workflow_input(Some(declared), Some(input), ValidateWorkflowInputOptions { require_all: Some(!test) })
            };
            let check = validate(&input.input)?;
            if !check.errors.is_empty() {
                // A refusal quotes (escaped, cut) what it was given: that is the redacted input, unless it fits.
                let redactor = create_redactor(&self.chain_secrets(&IndexMap::new(), Some(&input.parent_run_id)));
                let mut errors = validate(&redactor.value(input.input.clone()))?.errors;
                if errors.is_empty() {
                    errors = check.errors;
                    for error in &mut errors {
                        error.message = redactor.text(&error.message);
                    }
                }
                let lead = format!("The input does not fit the inputs of the sub-workflow \"{}\"", workflow.name);
                return Err(invalid_input(&lead, errors));
            }
            child_input = check.value.unwrap_or_default();
        }
        let (text, started_by) = parent.as_ref().map_or((None, None), |parent| {
            let run = parent.run.borrow();
            (Some(format!("From {}", run.workflow_name)), run.started_by.clone())
        });
        let spec = RunSpec {
            test,
            force: true,
            depth,
            parent_run_id: Some(input.parent_run_id.clone()),
            // gates: a child asks its top-level run's launcher.
            started_by,
            parent_attempt: input.attempt.filter(|_| bound_id.is_some()),
            run_id: bound_id,
            // The child carries only its own subtree of the frozen map.
            sub_workflows: frozen.as_ref().map(|frozen| subtree_of(id, frozen)),
            ..RunSpec::new(
                WorkflowRunTrigger { kind: WorkflowTriggerKind::Subworkflow, node_id: None, text, ..Default::default() },
                WorkflowTriggerPayload::Subworkflow(SubWorkflowTriggerPayload {
                    input: child_input,
                    parent_run_id: input.parent_run_id.clone(),
                    parent_node_id: input.parent_node_id.clone(),
                    untrusted: input.untrusted.filter(|untrusted| *untrusted),
                    ..Default::default()
                }),
            )
        };
        let launched = self.launch(workflow, spec).await?;
        // Forced: always started.
        Ok(started(launched.run_id.unwrap_or_default()))
    }

    // Cancel

    /// From this call on, awaited or not. False when no such run is active.
    fn cancel_run(self: &Rc<Self>, run_id: &str) -> Promise<bool> {
        let Some(a) = self.active_run(run_id).filter(|a| !a.finished.get()) else { return Promise::resolved(false) };
        if a.ending.borrow().is_none() {
            let ending = Ending {
                status: WorkflowRunStatus::Cancelled,
                error: Some("Cancelled.".into()),
                error_kind: None,
                final_output_node_id: None,
            };
            a.ending.replace(Some(ending));
        }
        if a.phase.get() == RunPhase::Queued {
            let finalized = self.finalize(&a);
            return rt::spawn(async move {
                finalized.await;
                true
            });
        }
        self.abort_run(&a);
        self.step(&a);
        Promise::resolved(true)
    }

    /// A definition is gone: its runs are cancelled, and never written again.
    fn workflow_deleted(self: &Rc<Self>, workflow_id: &str) {
        // A run whose record is being created: `launch` sees the mark and never starts it.
        for a in self.reserving.borrow().values().filter(|a| a.run.borrow().workflow_id == workflow_id) {
            a.no_persist.set(true);
        }
        for a in self.active_runs() {
            if a.run.borrow().workflow_id != workflow_id {
                continue;
            }
            a.no_persist.set(true);
            self.cancel_run(&a.id()).detach();
        }
    }

    // Resume

    /// The child run an attempt of a Run workflow block started: exactly its bound id ([`child_run_id_for`]); else, for a child an older build
    /// recorded (no binding), the newest unbound child of that block queued since the attempt started. `None`: it started none. Fails when that
    /// cannot be told (the caller marks the block interrupted: never a second child).
    async fn child_run_of(&self, parent_run_id: &str, node: &WorkflowNode, block: &PersistedBlockState) -> Result<Option<String>> {
        let bound = child_run_id_for(parent_run_id, &node.id, storage_attempt(block, None));
        if self.active.borrow().contains_key(&bound) || self.opts.run_store.exists(&bound).await? {
            return Ok(Some(bound));
        }
        let since = block.started_at.as_deref();
        let legacy = |run: &PersistedRun| {
            run.parent_run_id.as_deref() == Some(parent_run_id)
                && run.parent_attempt.is_none()
                && matches!(&run.trigger_payload, Some(WorkflowTriggerPayload::Subworkflow(payload)) if payload.parent_node_id == node.id)
                && since.is_none_or(|since| run.queued_at.as_str() >= since)
        };
        if let Some(a) = self.active_runs().iter().find(|a| legacy(&a.run.borrow())) {
            return Ok(Some(a.id()));
        }
        let Some(config) = node.config_of::<SubWorkflowConfig>() else { return Ok(None) };
        // Newest first, every page, until the runs are older than the attempt (no fixed window).
        let mut before = None;
        loop {
            let page = self.opts.run_store.list_for_workflow(&config.workflow_id, ListRunsOptions { before, limit: 200 }).await?;
            for summary in &page.runs {
                if since.is_some_and(|since| summary.queued_at.as_str() < since) {
                    return Ok(None);
                }
                if summary.parent_run_id.as_deref() != Some(parent_run_id) {
                    continue;
                }
                // Listed but unreadable (I/O, parse): not a definite absence; the lookup failed.
                let Some(run) = self.opts.run_store.load(&summary.id).await? else {
                    return Err(Error::new(format!("the run {} is listed but cannot be read", summary.id)));
                };
                if legacy(&run) {
                    return Ok(Some(run.id.clone()));
                }
            }
            if page.before.is_none() || page.runs.is_empty() {
                return Ok(None);
            }
            before = page.before;
        }
    }

    /// A block the restart cannot safely resume nor re-run: failed as interrupted.
    fn interrupt_block(self: &Rc<Self>, a: &Rc<ActiveRun>, node: &WorkflowNode, message: &str, now: String) {
        a.with_block(&node.id, |block| {
            block.status = WorkflowBlockStatus::Failed;
            block.handle = Some("error".into());
            block.error = Some(WorkflowBlockError::new(WorkflowBlockErrorKind::Interrupted, message));
            block.ended_at = Some(now);
        });
        self.mark_dirty(a, Some(&node.id));
        if !a.has_error_edge(&node.id) {
            self.fail_run(a, Ending::failed(format!("{}: {message}", node.name)));
        }
    }

    async fn resume_run(self: &Rc<Self>, mut run: PersistedRun) -> Option<Rc<ActiveRun>> {
        // Block ids key the run's state: an id this build refuses (`__proto__` from an older one) is never used as a key. (A run whose blocks
        // are no object is not a `PersistedRun`.)
        let mut ids = run.definition.nodes.iter().map(|node| &node.id).chain(run.blocks.keys());
        let refused = run.unresumable().or_else(|| (!ids.all(|id| WORKFLOW_GRAPH_ID_PATTERN.test(id))).then_some("malformed block id"));
        if let Some(error) = refused {
            self.logger().warn("workflow run cannot be resumed", json!({ "runId": run.id, "error": error }));
            run.status = WorkflowRunStatus::Interrupted;
            run.ended_at = Some(self.now_iso());
            run.error = Some("The run's saved state could not be read.".into());
            // Its temporary project is nobody's any more: due for the sweeper now (it skips a project with no `delete_after`).
            if let Some(temp) = run.temp_project.take_if(|temp| !temp.deleted) {
                run.temp_project = Some(WorkflowRunTempProject { path: temp.path, delete_after: Some(self.now_iso()), ..Default::default() });
            }
            let _ = self.opts.run_store.save(&run).await;
            return None;
        }
        let secrets = self.opts.secrets.resolve(&run.workflow_id);
        let redact_secrets = own_redact_secrets(&run.definition, &secrets, run.secret_expressions.as_deref());
        let a = Rc::new(ActiveRun::new(run, secrets, redact_secrets));
        // Blocks a newer definition shape may lack: make sure every executable node has a state.
        let mut states = Vec::new();
        {
            let mut run = a.run.borrow_mut();
            for node in executable_nodes(&*a.def) {
                run.blocks.entry(node.id.clone()).or_insert_with(|| new_block(node));
            }
            for (id, block) in &run.blocks {
                // Loops: a block waiting for its next pass reads as its latest finished one; one waiting at a loop's limit has finished its work
                // (its output is its own). One that finished otherwise (skipped, cancelled) in its latest pass has no output: never an earlier
                // pass's.
                if succeeded_or_failed(block.status) || is_loop_limit_wait(block.waiting_on.as_ref()).is_some() {
                    states.push((id.clone(), block.output.clone(), block.output_file.clone()));
                } else if !is_finished_block_status(block.status) {
                    let latest = latest_pass(block).filter(|pass| succeeded_or_failed(pass.status));
                    states.extend(latest.map(|pass| (id.clone(), pass.output.clone(), pass.output_file.clone())));
                }
            }
        }
        for (id, output, output_file) in states {
            if let Some(whole) = self.read_whole_output(output, output_file.as_deref()).await {
                a.outputs.borrow_mut().insert(id, whole);
            }
        }
        Some(a)
    }

    async fn resume_runs(self: &Rc<Self>) {
        let runs = match self.opts.run_store.list_unfinished().await {
            Ok(runs) => runs,
            Err(error) => {
                self.logger().error("workflow runs could not be listed for resume", json!({ "error": error.message() }));
                return;
            }
        };
        let mut to_walk = Vec::new();
        for run in runs {
            let (id, running) = (run.id.clone(), run.status == WorkflowRunStatus::Running);
            if self.active.borrow().contains_key(&id) {
                continue;
            }
            let Some(a) = self.resume_run(run).await else { continue };
            self.active.borrow_mut().insert(id, a.clone());
            if running {
                // Started before the restart: never queued, so a cancel meanwhile leaves its ending to `start_walk`.
                a.phase.set(RunPhase::Preparing);
                to_walk.push(a);
            }
        }
        // Parents know their children (a child names its parent), and a child redacts its ancestors' secrets too: parents first, so a grandchild
        // reads its parent's union.
        let mut by_depth = self.active_runs();
        by_depth.sort_by_key(|a| a.run.borrow().depth);
        for a in by_depth {
            let Some(parent_run_id) = a.parent_run_id() else { continue };
            if let Some(parent) = self.active_run(&parent_run_id) {
                parent.children.borrow_mut().insert(a.id());
            }
            let own = a.redact_secrets.borrow().clone();
            let secrets = Rc::new(self.chain_secrets(&own, Some(&parent_run_id)));
            a.redactor.replace(create_redactor(&secrets));
            a.redact_secrets.replace(secrets);
        }
        // (After the links: interrupting a block fails its run, which cancels the run's children.)
        // A Run workflow block found running without a WaitingOn (the engine stopped between marking it running and recording its child, e.g.
        // `launch` refused the child while stopping): adopt the child it did start, if any, else run the block again: it started nothing.
        for a in &to_walk {
            for node in a.def.nodes.iter().filter(|node| node.node_type() == WorkflowNodeType::Workflow) {
                let block = a.run.borrow().blocks.get(&node.id).cloned();
                let Some(block) = block.filter(|block| block.status == WorkflowBlockStatus::Running && block.waiting_on.is_none()) else { continue };
                match self.child_run_of(&a.id(), node, &block).await {
                    Err(error) => {
                        // Cannot tell whether this attempt started a child: interrupted, never re-run (retries or not): a child is never started
                        // twice.
                        let meta = json!({ "runId": a.id(), "nodeId": node.id, "error": error.message() });
                        self.logger().warn("a sub-workflow's child run could not be looked up", meta);
                        let message =
                            "The daemon restarted while this block was starting its sub-workflow, and whether it did could not be read.";
                        self.interrupt_block(a, node, message, self.now_iso());
                        continue;
                    }
                    Ok(Some(run_id)) => {
                        a.with_block(&node.id, |block| block.waiting_on = Some(ChildRunWait { run_id, extra: Map::new() }.into()));
                    }
                    Ok(None) => a.with_block(&node.id, |block| {
                        block.status = WorkflowBlockStatus::Pending;
                        block.attempt = (block.attempt - 1).max(0);
                        block.started_at = None;
                    }),
                }
                self.mark_dirty(a, Some(&node.id));
            }
        }
        for a in &to_walk {
            self.begin(a, true);
        }
        self.pump();
    }

    fn workflow(&self, workflow_id: &str) -> Result<Rc<Workflow>> {
        self.opts.store.get(workflow_id).ok_or_else(|| workflow_gone(workflow_id))
    }

    /// The block `node_id` of run `run_id` as it is now, held or on disk.
    async fn read_block(&self, run_id: &str, node_id: &str) -> Result<Option<PersistedBlockState>> {
        if let Some(a) = self.active_run(run_id) {
            return Ok(a.run.borrow().blocks.get(node_id).cloned());
        }
        Ok(self.opts.run_store.load(run_id).await?.and_then(|mut run| run.blocks.shift_remove(node_id)))
    }
}

#[async_trait(?Send)]
impl WorkflowEngine for WorkflowRuntimeEngine {
    async fn run(&self, workflow_id: &str, request: RunWorkflowRequest, caller: RunCaller) -> Result<RunWorkflowResponse> {
        let invalid = |status_code, message: &str| Err(refusal(status_code, WorkflowErrorCode::InvalidRequest, message));
        let workflow = self.workflow(workflow_id)?;
        // The definition read here is the one the run freezes (`launch(workflow, …)`): checking its revision now is atomic with what runs.
        if let Some(expected) = request.expected_revision {
            if expected < 0 {
                return invalid(400, "expectedRevision must be a non-negative integer.");
            }
            if workflow.revision != expected {
                let message = format!("The workflow is at revision {}, not {expected}.", workflow.revision);
                return Err(refusal(409, WorkflowErrorCode::RevisionConflict, message));
            }
        }
        valid(&workflow, "The workflow")?;
        let mut payload = WorkflowTriggerPayload::Manual(ManualTriggerPayload { input: request.input.clone().unwrap_or_default(), ..Default::default() });
        let mut trigger_node_id = None;
        if let Some(retry_of) = &request.retry_of {
            if self.active_run(retry_of).is_some() {
                return invalid(409, "That run is still running; retry it once it has ended.");
            }
            let Some(source) = self.opts.run_store.load(retry_of).await? else {
                return Err(refusal(404, WorkflowErrorCode::RunNotFound, format!("No run with id \"{retry_of}\".")));
            };
            if source.workflow_id != workflow_id {
                return invalid(400, "That run belongs to another workflow.");
            }
            if is_run_active(source.status) {
                return invalid(409, "That run has not ended.");
            }
            trigger_node_id = source.trigger.node_id.clone();
            payload = source.trigger_payload.unwrap_or(payload);
        }
        let mut from_node_id = request.from_node_id;
        let mut fresh_retry = false;
        if let Some(from) = &from_node_id {
            let node_type = executable_type(&workflow, from)?;
            if request.retry_of.is_some() && is_trigger_type(node_type) {
                // "Retry run": the whole run again from the trigger that fired, with the same event.
                trigger_node_id = from_node_id.take();
                fresh_retry = true;
            }
        }
        if trigger_node_id.is_none() && payload.kind() == WorkflowTriggerKind::Manual {
            trigger_node_id = manual_trigger_of(&workflow);
        }
        let retry = request.retry_of.is_some();
        let test = request.test == Some(true) || (from_node_id.is_some() && !retry);
        let kind = match (retry, test) {
            (true, _) => WorkflowTriggerKind::Retry,
            (false, true) => WorkflowTriggerKind::Test,
            (false, false) => WorkflowTriggerKind::Manual,
        };
        // Typed inputs: the run stores the validated, defaulted input. A retry reuses its source run's payload as it was,
        // never re-checked against a later inputs change; a test run applies defaults but does not need every required input.
        if !retry {
            if let Some(declared) = workflow_run_inputs(&workflow.nodes, trigger_node_id.as_deref()) {
                let options = ValidateWorkflowInputOptions { require_all: Some(!test) };
                let check = validate_workflow_input(Some(declared), request.input.as_ref(), options)?;
                if !check.errors.is_empty() {
                    return Err(invalid_input("The input does not fit the workflow's inputs", check.errors));
                }
                payload = WorkflowTriggerPayload::Manual(ManualTriggerPayload { input: check.value.unwrap_or_default(), ..Default::default() });
            }
        }
        let spec = RunSpec {
            test,
            force: request.force == Some(true),
            // gates: the daemon's word for who asked (the route's principal), never the request body's.
            started_by: Some(caller.started_by.unwrap_or(WorkflowRunStartedBy::Human)),
            retry_of: request.retry_of,
            fresh_retry,
            from_node_id,
            use_pinned: request.use_pinned == Some(true),
            ..RunSpec::new(WorkflowRunTrigger { kind, node_id: trigger_node_id, text: None, ..Default::default() }, payload)
        };
        self.this()?.launch(workflow, spec).await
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
        let workflow = self.workflow(workflow_id)?;
        executable_type(&workflow, node_id)?;
        valid(&workflow, "The workflow")?;
        let manual = manual_trigger_of(&workflow);
        // No input is given: the declared inputs' defaults, without requiring the rest.
        let declared = workflow_run_inputs(&workflow.nodes, manual.as_deref());
        let defaults = validate_workflow_input(declared, Some(&Value::Null), ValidateWorkflowInputOptions { require_all: Some(false) })?;
        let input = defaults.value.filter(|_| defaults.errors.is_empty()).unwrap_or_default();
        let trigger = WorkflowRunTrigger { kind: WorkflowTriggerKind::Test, node_id: manual, text: None, ..Default::default() };
        let spec = RunSpec {
            test: true,
            force: true,
            from_node_id: Some(node_id.to_owned()),
            test_node_only: true,
            use_pinned: true,
            started_by: Some(WorkflowRunStartedBy::Human),
            ..RunSpec::new(trigger, WorkflowTriggerPayload::Manual(ManualTriggerPayload { input, ..Default::default() }))
        };
        self.this()?.launch(workflow, spec).await
    }

    async fn cancel(&self, run_id: &str) -> Result<bool> {
        Ok(self.this()?.cancel_run(run_id).await)
    }

    async fn wait_for_run(&self, run_id: &str) -> Result<RunResult> {
        self.wait_for(run_id).await
    }

    async fn get_run(&self, run_id: &str) -> Result<Option<WorkflowRun>> {
        if let Some(a) = self.active_run(run_id) {
            return Ok(Some(public_run(&a.run.borrow())));
        }
        Ok(self.opts.run_store.load(run_id).await?.as_ref().map(public_run))
    }

    async fn list_runs(&self, workflow_id: &str, opts: ListRunsOptions) -> Result<ListWorkflowRunsResponse> {
        self.opts.run_store.list_for_workflow(workflow_id, opts).await
    }

    async fn node_output(&self, run_id: &str, node_id: &str) -> Result<NodeOutput> {
        let a = self.active_run(run_id);
        let Some(block) = self.read_block(run_id, node_id).await? else { return Ok(NodeOutput::default()) };
        let whole = a.and_then(|a| a.outputs.borrow().get(node_id).cloned());
        if whole.is_some() {
            return Ok(NodeOutput { found: true, output: whole });
        }
        let output = self.read_whole_output(block.output.clone(), block.output_file.as_deref()).await;
        Ok(NodeOutput { found: true, output })
    }

    async fn node_log_path(&self, run_id: &str, node_id: &str, stream: LogStream) -> Result<Option<String>> {
        let block = self.read_block(run_id, node_id).await?;
        let Some(block) = block.filter(|block| has_log(block.r#type) && block.attempt >= 1) else { return Ok(None) };
        let dir = self.opts.run_store.attempt_dir(run_id, node_id, storage_attempt(&block, None)).await?;
        Ok(Some(path::join(&[&dir, &format!("{}.log", stream.as_str())])))
    }

    fn is_node_log_live(&self, run_id: &str, node_id: &str) -> bool {
        let Some(a) = self.active_run(run_id).filter(|a| !a.finished.get()) else { return false };
        let run = a.run.borrow();
        let Some(block) = run.blocks.get(node_id).filter(|block| has_log(block.r#type)) else { return false };
        matches!(block.status, WorkflowBlockStatus::Running | WorkflowBlockStatus::Queued | WorkflowBlockStatus::Waiting)
    }

    async fn delete_temp_project(&self, run_id: &str) -> Result<bool> {
        if self.active_run(run_id).is_some() {
            return Ok(false);
        }
        let engine = self.this()?;
        let run_id = run_id.to_owned();
        let deleted = rt::spawn(async move {
            let run_store = &engine.opts.run_store;
            let Some(mut run) = run_store.load(&run_id).await?.filter(|run| !is_run_active(run.status)) else { return Ok(false) };
            let Some(temp) = run.temp_project.clone().filter(|temp| !temp.deleted) else { return Ok(false) };
            engine.opts.services.projects.delete_project(&temp.path).await?;
            run.temp_project = Some(WorkflowRunTempProject { path: temp.path, deleted: true, ..Default::default() });
            run_store.save(&run).await?;
            let payload = json!({ "run": json::to_value(&to_run_summary(&run)), "blocks": [] });
            engine.emit(WorkflowsEventType::WorkflowRunUpdated, payload);
            engine.emit_upserted(&run.workflow_id);
            Ok(true)
        });
        deleted.await
    }

    async fn report_step_result(&self, session_id: &str, report: StepReportArgs) -> Result<ReportWorkflowStepResponse> {
        let engine = self.this()?;
        let Some((a, node)) = self.reporting_pass_of(session_id) else {
            return Err(refusal(403, WorkflowErrorCode::NotAWorkflowStep, NOT_A_REPORTING_STEP));
        };
        let checked = check_step_report(&step_report_decl(&*node), &report)?.map_err(|problems| {
            let problems: Vec<String> = problems.iter().map(|problem| format!("- {problem}")).collect();
            let message = format!("The report was not recorded:\n{}", problems.join("\n"));
            refusal(400, WorkflowErrorCode::InvalidReport, message)
        })?;
        let report = WorkflowStepReport {
            outcome: checked.outcome,
            summary: checked.summary,
            outputs: checked.outputs,
            session_id: session_id.to_owned(),
            reported_at: self.now_iso(),
            origin: rt::Origin::new(),
        };
        let report = redact_as(&*a.redactor(), &report)?;
        let mut before = (0, false);
        a.with_block(&node.id, |block| before = (block.attempt, block.report.replace(report.clone()).is_some()));
        let (attempt, replaced) = before;
        engine.mark_dirty(&a, Some(&node.id));
        let mut event = Map::from_iter([
            ("type".to_owned(), json!("block.report")),
            ("nodeId".to_owned(), json!(node.id)),
            ("attempt".to_owned(), json!(attempt)),
        ]);
        if let Some(outcome) = &report.outcome {
            event.insert("outcome".into(), json!(outcome));
        }
        event.insert("replaced".into(), json!(replaced));
        self.append_event(&a, Value::Object(event));
        // Persisted before the tool answers: the executor reads it from the run after a restart.
        if let Some(detail) = self.save(&a, false).await {
            let message = format!("The report could not be saved ({detail}); call report_step_result again.");
            return Err(refusal(503, WorkflowErrorCode::WorkflowsUnavailable, message));
        }
        let run = a.run.borrow();
        Ok(ReportWorkflowStepResponse {
            recorded: true,
            run_id: run.id.clone(),
            workflow_id: run.workflow_id.clone(),
            node_id: node.id.clone(),
            node_name: node.name.clone(),
            replaced,
            report,
        })
    }

    async fn account_preview(&self, chain: Vec<AgentChainEntry>, project_path: Option<&str>) -> Result<AccountSelectionDecision> {
        if let Some(account_preview) = &self.opts.account_preview {
            return account_preview(chain, project_path).await;
        }
        Ok(AccountSelectionDecision {
            chosen: None,
            reason: "Account selection is not available on this daemon.".into(),
            usage_as_of: None,
            skipped: Vec::new(),
            earliest_reset_at: None,
            origin: rt::Origin::new(),
        })
    }

    fn summarize(&self, workflow: &Rc<Workflow>) -> Result<WorkflowSummary> {
        (self.opts.summarize)(workflow)
    }

    async fn resume(&self) -> Result<()> {
        self.this()?.resume_runs().await;
        Ok(())
    }

    fn start(&self) {
        if let Some(engine) = self.me.upgrade() {
            engine.pump();
        }
    }

    async fn stop(&self) -> Result<()> {
        if self.stopped.get() {
            return Ok(());
        }
        self.stopping.set(true);
        for subscription in self.subscriptions.take() {
            subscription.off();
        }
        // The last state of every run reaches disk; then nothing more is written.
        let saves: Vec<Promise<Option<String>>> = self.active_runs().iter().map(|a| self.save(a, true)).collect();
        for saved in saves {
            saved.await;
        }
        self.stopped.set(true);
        for a in self.active_runs() {
            a.lifetime.abort();
            Self::cancel_publish_timer(&a);
            a.release_slots();
        }
        Ok(())
    }
}

fn workflow_gone(workflow_id: &str) -> Error {
    refusal(404, WorkflowErrorCode::WorkflowNotFound, format!("No workflow with id \"{workflow_id}\"."))
}

/// The type of the block `node_id`; a note is none.
fn executable_type(workflow: &Workflow, node_id: &str) -> Result<WorkflowNodeType> {
    let node = workflow.nodes.iter().find(|node| node.id == node_id).map(|node| node.node_type());
    node.filter(|r#type| *r#type != WorkflowNodeType::Note)
        .ok_or_else(|| refusal(404, WorkflowErrorCode::NodeNotFound, format!("No block with id \"{node_id}\".")))
}

fn manual_trigger_of(workflow: &Workflow) -> Option<String> {
    let manual = |node: &&WorkflowNode| node.node_type() == WorkflowNodeType::TriggerManual && node.disabled != Some(true);
    workflow.nodes.iter().find(manual).map(|node| node.id.clone())
}

fn has_log(r#type: WorkflowNodeType) -> bool {
    matches!(r#type, WorkflowNodeType::Code | WorkflowNodeType::Shell)
}

#[async_trait(?Send)]
impl TriggerHost for WorkflowRuntimeEngine {
    fn enabled_triggers(&self, r#type: WorkflowNodeType) -> Vec<EnabledTrigger> {
        let mut out = Vec::new();
        for workflow in self.opts.store.list().iter().filter(|workflow| workflow.enabled) {
            for node in workflow.nodes.iter().filter(|node| node.node_type() == r#type && node.disabled != Some(true)) {
                out.push(EnabledTrigger { workflow: workflow.clone(), node: Rc::new(node.clone()) });
            }
        }
        out
    }

    async fn fire(&self, request: FireRequest) -> Result<RunWorkflowResponse> {
        let workflow = self.workflow(&request.workflow_id)?;
        let spec = RunSpec::fired(request);
        if let Some(problems) = validation_errors(&workflow) {
            let error = format!("The workflow has errors: {}", first_message(&problems));
            let detail = StubDetail { error: Some(error), ..Default::default() };
            let run_id = self.record_stub(&workflow, &spec, WorkflowRunStatus::Failed, detail, (self.opts.mint_id)()).await;
            return Ok(RunWorkflowResponse { run_id: Some(run_id), ..Default::default() });
        }
        self.this()?.launch(workflow, spec).await
    }

    async fn record_skipped(&self, request: FireRequest, reason: WorkflowRunSkipReason) -> Result<()> {
        let Some(workflow) = self.opts.store.get(&request.workflow_id) else { return Ok(()) };
        let detail = StubDetail { skip_reason: Some(reason), ..Default::default() };
        self.record_stub(&workflow, &RunSpec::fired(request), WorkflowRunStatus::Skipped, detail, (self.opts.mint_id)()).await;
        Ok(())
    }

    fn on_definitions_changed(&self, listener: Rc<dyn Fn()>) -> Subscription {
        let deleted = listener.clone();
        let off = [self.opts.store.on_changed(Rc::new(move |_| listener())), self.opts.store.on_deleted(Rc::new(move |_| deleted()))];
        Subscription::new(move || off.iter().for_each(Subscription::off))
    }
}

/// The engine as its gate host and its parking see it: weakly, since it owns both. With the engine gone there are no runs.
struct EngineLink {
    engine: Weak<WorkflowRuntimeEngine>,
    clock: Rc<dyn Clock>,
    mint_id: MintId,
    notifier: Option<Rc<dyn WorkflowNotifier>>,
}

/// gates: one active run, as the gate host sees it.
struct RunAccess {
    engine: Rc<WorkflowRuntimeEngine>,
    a: Rc<ActiveRun>,
}
impl RunAccess {
    fn of(engine: &Rc<WorkflowRuntimeEngine>, a: Rc<ActiveRun>) -> Rc<dyn GateRunAccess> {
        Rc::new(Self { engine: engine.clone(), a })
    }
}
impl GateRunAccess for RunAccess {
    fn run(&self) -> &RefCell<PersistedRun> {
        &self.a.run
    }
    fn workflow(&self) -> Rc<Workflow> {
        self.a.def.clone()
    }
    fn alive(&self) -> bool {
        self.engine.alive(&self.a)
    }
    fn redactor(&self) -> Rc<dyn Redactor> {
        self.a.redactor()
    }
    fn save(&self) -> Promise<Option<String>> {
        self.engine.save(&self.a, false)
    }
    fn touched(&self, gate_id: Option<&str>, persist: bool) {
        if let Some(gate_id) = gate_id {
            self.a.gates_dirty.borrow_mut().insert(gate_id.to_owned());
        }
        self.engine.mark_dirty(&self.a, None);
        if persist {
            self.engine.save(&self.a, false).detach();
        }
    }
    fn parent(&self) -> Option<Rc<dyn GateRunAccess>> {
        let parent = self.engine.active_run(&self.a.parent_run_id()?)?;
        Some(Self::of(&self.engine, parent))
    }
    fn children(&self) -> Vec<Rc<dyn GateRunAccess>> {
        let children = self.a.children.borrow();
        let active = children.iter().filter_map(|id| self.engine.active_run(id)).filter(|child| !child.finished.get());
        active.map(|child| Self::of(&self.engine, child)).collect()
    }
}

#[async_trait(?Send)]
impl GateHostDeps for EngineLink {
    fn clock(&self) -> Rc<dyn Clock> {
        self.clock.clone()
    }
    fn mint_id(&self) -> String {
        (self.mint_id)()
    }
    fn access(&self, run_id: &str) -> Option<Rc<dyn GateRunAccess>> {
        let engine = self.engine.upgrade()?;
        let a = engine.active_run(run_id)?;
        Some(RunAccess::of(&engine, a))
    }
    fn active_runs(&self) -> Vec<Rc<dyn GateRunAccess>> {
        let Some(engine) = self.engine.upgrade() else { return Vec::new() };
        engine.active_runs().into_iter().map(|a| RunAccess::of(&engine, a)).collect()
    }
    async fn load_run(&self, run_id: &str) -> Result<Option<PersistedRun>> {
        let Some(engine) = self.engine.upgrade() else { return Ok(None) };
        engine.opts.run_store.load(run_id).await
    }
    async fn retained_runs(&self) -> Result<Vec<PersistedRun>> {
        let Some(engine) = self.engine.upgrade() else { return Ok(Vec::new()) };
        Ok(engine.retained_runs().await)
    }
    fn notifier(&self) -> Option<Rc<dyn WorkflowNotifier>> {
        self.notifier.clone()
    }
    fn stopped(&self) -> bool {
        self.engine.upgrade().is_none_or(|engine| engine.stopped.get() || engine.stopping.get())
    }
}

impl ParkingDeps<ActiveRun> for EngineLink {
    fn clock(&self) -> Rc<dyn Clock> {
        self.clock.clone()
    }
    fn max_concurrent_runs(&self) -> i64 {
        DEFAULT_ENGINE_LIMITS.max_concurrent_runs as i64
    }
    fn get(&self, run_id: &str) -> Option<Rc<ActiveRun>> {
        self.engine.upgrade()?.active_run(run_id)
    }
    fn all(&self) -> Vec<Rc<ActiveRun>> {
        self.engine.upgrade().map(|engine| engine.active_runs()).unwrap_or_default()
    }
    fn node_type(&self, r: &Rc<ActiveRun>, node_id: &str) -> Option<WorkflowNodeType> {
        r.nodes.get(node_id).map(|node| node.node_type())
    }
    fn walking(&self, r: &Rc<ActiveRun>) -> bool {
        let alive = self.engine.upgrade().is_some_and(|engine| engine.alive(r));
        alive && r.phase.get() == RunPhase::Walking && r.ending.borrow().is_none()
    }
    fn counts(&self, r: &Rc<ActiveRun>) -> bool {
        r.counts_toward_cap()
    }
    fn timeout_minutes(&self, r: &Rc<ActiveRun>) -> Option<f64> {
        r.def.settings.run_timeout_minutes
    }
    fn lifetime(&self, r: &Rc<ActiveRun>) -> AbortSignal {
        r.lifetime.signal()
    }
    fn changed(&self, r: &Rc<ActiveRun>) {
        let Some(engine) = self.engine.upgrade() else { return };
        engine.mark_dirty(r, None);
        engine.save(r, false).detach();
    }
    fn on_timeout(&self, r: &Rc<ActiveRun>, minutes: f64) {
        let Some(engine) = self.engine.upgrade() else { return };
        if !engine.alive(r) || r.ending.borrow().is_some() {
            return;
        }
        let parked = r.run.borrow().parked_ms.is_some_and(|ms| ms > 0);
        let parked = if parked { " (time waiting on gates and timers not counted)" } else { "" };
        let s = if minutes == 1.0 { "" } else { "s" };
        engine.fail_run(r, Ending::failed(format!("The run timed out after {} minute{s}{parked}.", num::to_string(minutes))));
        engine.step(r);
    }
    fn resume(&self, r: &Rc<ActiveRun>) {
        if let Some(engine) = self.engine.upgrade() {
            engine.step(r);
        }
    }
    fn wake(&self) {
        let Some(engine) = self.engine.upgrade().filter(|engine| !engine.pump_queued.replace(true)) else { return };
        rt::spawn(async move {
            turn().await;
            engine.pump_queued.set(false);
            engine.pump();
        })
        .detach();
    }
}
