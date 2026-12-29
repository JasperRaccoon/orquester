//! Port of apps/daemon/src/workflows/run-context.ts
//!
//! The engine's pure helpers: limits, per-type timeouts, output capping, the run views that cross the wire, and a resumable wall-clock
//! sleep.
use indexmap::IndexMap;
use orq_api_5::api_pkg::{
    ExpressionContext, ExpressionPathKey, ExpressionRoot, TemplateSegment, WORKFLOW_LIMITS, Workflow, WorkflowBlockRun, WorkflowBlockStatus,
    WorkflowErrorCode, WorkflowInputError, WorkflowNode, WorkflowProblem, WorkflowRun, WorkflowRunSummary, evaluate_expression,
    node_template_fields, parse_template,
};
use orq_config_3::config_pkg::WorkflowNodeConfig;
use orq_workflows_1::workflows::contracts::{Clock, ClockTimer, PersistedBlockState, PersistedRun};
use rt::abort::AbortSignal;
use rt::date::Date;
use rt::json::{self, Map, Value};
use rt::{Deferred, ErrorClass, Promise};
use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::rc::Rc;

// Errors the engine answers its callers with (routes, MCP)

/// A refusal with a wire code and an HTTP status.
#[derive(Clone, Debug, PartialEq)]
pub struct WorkflowEngineError {
    pub status_code: i64,
    pub code: WorkflowErrorCode,
    pub message: String,
    /// `INVALID_WORKFLOW`.
    pub problems: Option<Vec<WorkflowProblem>>,
    /// `INVALID_INPUT`.
    pub input_errors: Option<Vec<WorkflowInputError>>,
}
impl WorkflowEngineError {
    /// `new WorkflowEngineError(statusCode, code, message)`; the rest with `WorkflowEngineError { problems: Some(…), ..Self::new(…) }`.
    pub fn new(status_code: i64, code: WorkflowErrorCode, message: impl Into<String>) -> Self {
        Self { status_code, code, message: message.into(), problems: None, input_errors: None }
    }
}
impl ErrorClass for WorkflowEngineError {
    fn name(&self) -> Cow<'static, str> {
        "WorkflowEngineError".into()
    }
    fn message(&self) -> String {
        self.message.clone()
    }
    fn code(&self) -> Option<String> {
        Some(self.code.as_str().to_owned())
    }
    fn props(&self) -> Map<String, Value> {
        let mut props = Map::from_iter([("statusCode".to_owned(), self.status_code.into())]);
        if let Some(problems) = &self.problems {
            props.insert("problems".into(), json::to_value(problems));
        }
        if let Some(input_errors) = &self.input_errors {
            props.insert("inputErrors".into(), json::to_value(input_errors));
        }
        props
    }
    fn own_keys(&self) -> &'static [&'static str] {
        &["statusCode", "code", "problems", "inputErrors", "name"]
    }
}

/// `set_waiting_on`'s error once the engine has stopped (or the run was finalized): the state can no longer reach disk, so the executor must
/// NOT go on to its side effect; the next engine resumes the block from what `run.json` last held.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct EngineStoppedError;
impl ErrorClass for EngineStoppedError {
    fn name(&self) -> Cow<'static, str> {
        "EngineStoppedError".into()
    }
    fn message(&self) -> String {
        "The workflow engine stopped; this block resumes after the restart.".into()
    }
}

/// `set_waiting_on`'s error when `run.json` could not be written: the executor must NOT go on to its side effect, which a restart would not find.
/// The block fails, and may be retried. The gate host answers with it too, for a gate's change it undid.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WaitNotSavedError {
    pub detail: String,
}
impl ErrorClass for WaitNotSavedError {
    fn name(&self) -> Cow<'static, str> {
        "WaitNotSavedError".into()
    }
    fn message(&self) -> String {
        format!("The block's progress could not be saved: {}", self.detail)
    }
}

/// `run_child` cannot tell whether this attempt's child run exists (its record unreadable, or one still being started): the block fails
/// `interrupted` and is never retried; a child is never started twice.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChildRunUnknownError {
    pub message: String,
}
impl ChildRunUnknownError {
    pub fn new(message: impl Into<String>) -> Self {
        Self { message: message.into() }
    }
}
impl ErrorClass for ChildRunUnknownError {
    fn name(&self) -> Cow<'static, str> {
        "ChildRunUnknownError".into()
    }
    fn message(&self) -> String {
        self.message.clone()
    }
}

// Limits

/// The shape of [`DEFAULT_ENGINE_LIMITS`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EngineLimits {
    pub max_concurrent_runs: usize,
    pub max_concurrent_agent_blocks: usize,
    pub max_concurrent_processes: usize,
    pub max_sub_workflow_depth: i64,
    pub max_output_bytes: usize,
    pub inline_output_preview_bytes: usize,
    /// Minimum spacing of `workflowRun.updated` per run (≤ 4/s).
    pub event_interval_ms: i64,
    /// How long an ending run waits for blocks that ignore their abort before finalizing anyway.
    pub ending_grace_ms: i64,
    /// How many recent runs `fromNodeId` searches for upstream outputs.
    pub seed_search_runs: i64,
}

pub const DEFAULT_ENGINE_LIMITS: EngineLimits = EngineLimits {
    max_concurrent_runs: WORKFLOW_LIMITS.max_concurrent_runs,
    max_concurrent_agent_blocks: WORKFLOW_LIMITS.max_concurrent_agent_blocks,
    max_concurrent_processes: WORKFLOW_LIMITS.max_concurrent_processes,
    max_sub_workflow_depth: WORKFLOW_LIMITS.max_sub_workflow_depth,
    max_output_bytes: WORKFLOW_LIMITS.max_output_bytes,
    inline_output_preview_bytes: WORKFLOW_LIMITS.inline_output_preview_bytes,
    event_interval_ms: 250,
    ending_grace_ms: 30_000,
    seed_search_runs: 20,
};

const MINUTE: f64 = 60_000.0;

/// A block's timeout in ms, its type's default and maximum applied; infinite for none.
pub fn block_timeout_ms(node: &WorkflowNode) -> f64 {
    let node_minutes = node.timeout_minutes.filter(|minutes| *minutes > 0.0);
    let process = |own: Option<f64>| {
        let limit = WORKFLOW_LIMITS.process_timeout_minutes;
        own.or(node_minutes).unwrap_or(limit.default as f64).min(limit.max as f64) * MINUTE
    };
    match &node.config {
        WorkflowNodeConfig::Code(config) => process(config.timeout_minutes),
        WorkflowNodeConfig::Shell(config) => process(config.timeout_minutes),
        WorkflowNodeConfig::Http(config) => {
            let limit = WORKFLOW_LIMITS.http_timeout_seconds;
            let seconds = config.timeout_seconds.or(node_minutes.map(|minutes| minutes * 60.0)).unwrap_or(limit.default as f64);
            seconds.min(limit.max as f64) * 1000.0
        }
        WorkflowNodeConfig::Agent(config) => {
            node_minutes.unwrap_or(config.max_minutes as f64).min(WORKFLOW_LIMITS.agent_max_minutes.max as f64) * MINUTE
        }
        WorkflowNodeConfig::Wait(_) => WORKFLOW_LIMITS.wait_max_minutes as f64 * MINUTE,
        WorkflowNodeConfig::Workflow(_) => node_minutes.map_or(f64::INFINITY, |minutes| minutes * MINUTE),
        // Exempt from the 5-minute default: its phases carry their own deadlines.
        WorkflowNodeConfig::Gate(_) => f64::INFINITY,
        _ => node_minutes.unwrap_or(5.0) * MINUTE,
    }
}

/// How many times a block may run: 1 to 10.
pub fn max_tries_of(node: &WorkflowNode) -> i64 {
    node.retry.as_ref().map_or(1, |retry| retry.max_tries.clamp(1, 10))
}

/// The wait before a retry, in ms (at most an hour).
pub fn retry_delay_ms(node: &WorkflowNode) -> f64 {
    let seconds = node.retry.as_ref().map_or(0.0, |retry| retry.delay_seconds);
    if seconds > 0.0 { seconds.min(3600.0) * 1000.0 } else { 0.0 }
}

// Waiting on the wall clock

/// Re-armed at most this far ahead, so a clock jump is absorbed within a minute.
const MAX_TIMER_STEP_MS: f64 = 60_000.0;

struct Sleep {
    clock: Rc<dyn Clock>,
    until: Date,
    signal: AbortSignal,
    listener: Cell<Option<u64>>,
    timer: RefCell<Option<ClockTimer>>,
    done: Deferred<bool>,
}
impl Sleep {
    fn arm(self: Rc<Self>) {
        let left = self.until.get_time() - self.clock.now().get_time();
        if left <= 0.0 {
            if let Some(id) = self.listener.take() {
                self.signal.off(id);
            }
            self.done.resolve(true);
            return;
        }
        let next = self.clone();
        let timer = self.clock.set_timeout(Box::new(move || next.arm()), left.min(MAX_TIMER_STEP_MS) as i64);
        *self.timer.borrow_mut() = Some(timer);
    }
}

/// Resolves true once the wall clock reaches `until`, false when `signal` aborts first. Armed at once. Re-arms in steps of at most a minute
/// and reads the clock each time: a restart or a clock jump never stretches a deadline.
pub fn sleep_until(clock: &Rc<dyn Clock>, until: Date, signal: &AbortSignal) -> Promise<bool> {
    if signal.aborted() {
        return Promise::resolved(false);
    }
    let sleep = Rc::new(Sleep {
        clock: clock.clone(),
        until,
        signal: signal.clone(),
        listener: Cell::new(None),
        timer: RefCell::default(),
        done: Deferred::new(),
    });
    let aborted = sleep.clone();
    sleep.listener.set(Some(signal.on_abort(move |_| {
        let timer = aborted.timer.borrow_mut().take();
        if let Some(timer) = timer {
            timer.cancel();
        }
        aborted.done.resolve(false);
    })));
    let promise = sleep.done.promise();
    sleep.arm();
    promise
}

// Outputs

/// JSON text of a value; `None` for `None` (JS `undefined`). Every Rust value serializes, so TS's third answer (`null`) has no counterpart.
pub fn json_text(value: Option<&Value>) -> Option<String> {
    value.map(json::stringify)
}

/// The size of a value's JSON text in UTF-8 bytes; 0 for `None` (JS `undefined`).
pub fn json_bytes(value: Option<&Value>) -> usize {
    json_text(value).map_or(0, |text| text.len())
}

/// The first `max_bytes` UTF-8 bytes of `text`, never splitting a character.
pub fn truncate_utf8(text: &str, max_bytes: usize) -> String {
    text[..text.floor_char_boundary(max_bytes)].to_owned()
}

/// The last `max_bytes` UTF-8 bytes of `text`, never splitting a character.
pub fn tail_utf8(text: &str, max_bytes: usize) -> String {
    text[text.ceil_char_boundary(text.len().saturating_sub(max_bytes))..].to_owned()
}

/// The inline preview of an output too big to inline: its text (a string's own, else pretty JSON), cut.
pub fn output_preview(value: &Value, max_bytes: usize) -> String {
    let text = match value {
        Value::String(text) => text.clone(),
        value => json::stringify_pretty(value, 2),
    };
    format!("{}\n… (truncated — the whole output is available separately)", truncate_utf8(&text, max_bytes.saturating_sub(64)))
}

// Secrets

/// Adds the secrets of a run above to those `union` redacts. A name both hold with different values keeps both (the ancestor's under a
/// suffixed name).
pub fn add_parent_secrets(union: &mut IndexMap<String, String>, above: &IndexMap<String, String>) {
    for (name, value) in above {
        let mut key = name.clone();
        let mut n = 1;
        while union.get(&key).is_some_and(|held| held != value) {
            key = if n == 1 { format!("{name} (parent)") } else { format!("{name} (parent {n})") };
            n += 1;
        }
        union.insert(key, value.clone());
    }
}

/// The texts `template`'s filters make of a secret (`{{ secrets.X | upper }}`), each filter's own, by `X | upper`: a redactor of the raw
/// values finds none of them. A text that `default` gives in place of an empty one is not a secret's.
fn filtered_secret_texts(template: &str, secrets: &IndexMap<String, String>) -> IndexMap<String, String> {
    let mut texts = IndexMap::new();
    let context = ExpressionContext { secrets: secrets.clone(), ..Default::default() };
    for mut expr in parse_template(template).segments.into_iter().filter_map(|segment| match segment {
        TemplateSegment::Expr(expr) if expr.root == ExpressionRoot::Secrets => Some(expr),
        _ => None,
    }) {
        let [ExpressionPathKey::Key(name)] = expr.path.as_slice() else { continue };
        let mut name = name.clone();
        let filters = std::mem::take(&mut expr.filters);
        let mut value = evaluate_expression(&expr, &context).value;
        for filter in filters {
            if json::non_empty(value.as_ref().and_then(Value::as_str)).is_none() {
                break;
            }
            let arg = filter.args.first().map(|arg| format!("({})", json::stringify(arg))).unwrap_or_default();
            name.push_str(&format!(" | {}{arg}", filter.name));
            expr.filters.push(filter);
            value = evaluate_expression(&expr, &context).value;
            if let Some(Value::String(text)) = &value {
                texts.insert(name.clone(), text.clone());
            }
        }
    }
    texts
}

/// The expressions of `template` that filter a secret (`secrets.X | upper`), as written.
pub fn filtered_secret_expressions(template: &str) -> Vec<String> {
    let expressions = parse_template(template).segments.into_iter().filter_map(|segment| match segment {
        TemplateSegment::Expr(expr) if expr.root == ExpressionRoot::Secrets && !expr.filters.is_empty() => Some(expr.source),
        _ => None,
    });
    expressions.collect()
}

/// What a run of `workflow` redacts of its own: its secrets, and the texts its blocks' templates and `expressions`
/// ([`PersistedRun::secret_expressions`]) make of them. Reads a damaged definition as far as it can.
pub fn own_redact_secrets(workflow: &Workflow, secrets: &IndexMap<String, String>, expressions: Option<&[String]>) -> IndexMap<String, String> {
    let fields = workflow.nodes.iter().flat_map(node_template_fields).map(|field| field.value);
    let saved = expressions.unwrap_or_default().iter().map(|expression| format!("{{{{ {expression} }}}}"));
    let mut own: IndexMap<_, _> = fields.chain(saved).flat_map(|template| filtered_secret_texts(&template, secrets)).collect();
    own.extend(secrets.clone());
    own
}

// Views

/// Summary fields shared by the engine's events and the persisted run index: this build's fields only, never the record's unknown keys.
pub fn to_run_summary(run: &PersistedRun) -> WorkflowRunSummary {
    WorkflowRunSummary {
        id: run.id.clone(),
        workflow_id: run.workflow_id.clone(),
        workflow_name: run.workflow_name.clone(),
        status: run.status,
        skip_reason: run.skip_reason,
        trigger: run.trigger.clone(),
        test: run.test,
        queued_at: run.queued_at.clone(),
        started_at: run.started_at.clone(),
        ended_at: run.ended_at.clone(),
        duration_ms: run.duration_ms,
        current: run.current.clone(),
        error: run.error.clone(),
        error_kind: run.error_kind.clone(),
        project_path: run.project_path.clone(),
        temp_project: run.temp_project.clone(),
        parent_run_id: run.parent_run_id.clone(),
        retry_of: run.retry_of.clone(),
        // gates
        pending_gates: run.pending_gates.filter(|count| *count > 0),
        pending_person_gates: run.pending_person_gates.filter(|count| *count > 0),
        parked: run.parked.filter(|parked| *parked),
        skip_detail: run.skip_detail.clone(),
        extra: Map::new(),
    }
}

/// A block as it crosses the wire: no `waiting_on`, no output file paths, no loop bookkeeping; its keys as the engine set them, `passes` last.
pub fn public_block(block: &PersistedBlockState) -> WorkflowBlockRun {
    let passes = block.passes.as_ref().map(|passes| passes.iter().map(|pass| pass.pass.clone()).collect());
    let origin = block.origin.in_order(block.keys_in_order(&[])).then("passes");
    WorkflowBlockRun { passes, origin, ..block.block.clone() }
}

/// A run as it crosses the wire.
pub fn public_run(run: &PersistedRun) -> WorkflowRun {
    WorkflowRun {
        summary: to_run_summary(run),
        definition: (*run.definition).clone(),
        sub_workflow_revisions: sub_workflow_revisions_of(run),
        trigger_payload: run.trigger_payload.clone(),
        blocks: run.blocks.iter().map(|(id, block)| (id.clone(), public_block(block))).collect(),
        taken_edges: run.taken_edges.clone(),
        dead_edges: run.dead_edges.clone(),
        final_output: run.final_output.clone(),
        // gates
        started_by: run.started_by.clone(),
        gates: run.gates.clone(),
        loop_counters: run.loop_counters.clone(),
        loop_limits: run.loop_limits.clone(),
        parked_ms: run.parked_ms,
        parked_since: run.parked_since.clone(),
        as_read: run.as_read.as_ref().map(|read| Rc::new(read.cut(cut_to_public).in_order(PUBLIC_RUN_KEYS.map(Into::into).to_vec()))),
    }
}

/// The keys of [`public_run`]'s object, in its order.
#[rustfmt::skip]
const PUBLIC_RUN_KEYS: [&str; 34] = [
    "id", "workflowId", "workflowName", "status", "trigger", "test", "queuedAt", "skipReason", "startedAt", "endedAt", "durationMs",
    "current", "error", "errorKind", "projectPath", "tempProject", "parentRunId", "retryOf", "pendingGates", "pendingPersonGates",
    "parked", "skipDetail", "definition", "triggerPayload", "blocks", "takenEdges", "deadEdges", "finalOutput", "startedBy", "gates",
    "parkedMs", "parkedSince", "loopCounters", "loopLimits",
];

/// What [`public_run`] leaves of a run's JSON.
fn cut_to_public(run: &mut Value) {
    cut_store_keys_of_blocks(run);
    let Value::Object(run) = run else { return };
    let mut kept = Map::new();
    for key in PUBLIC_RUN_KEYS {
        let served = |value: &Value| match key {
            "pendingGates" | "pendingPersonGates" => value.as_f64().is_some_and(|count| count > 0.0),
            "parked" => *value == Value::Bool(true),
            "skipDetail" => value.is_string(),
            _ => true,
        };
        if let Some(value) = run.shift_remove(key).filter(served) {
            kept.insert(key.into(), value);
        }
    }
    *run = kept;
}

/// Takes the store's own keys out of a run's blocks and their passes, whatever they hold ([`public_block`]).
pub fn cut_store_keys_of_blocks(run: &mut Value) {
    let blocks = run.get_mut("blocks").and_then(Value::as_object_mut);
    for block in blocks.into_iter().flat_map(Map::values_mut).filter_map(Value::as_object_mut) {
        for key in ["waitingOn", "outputFile", "passAttemptBase", "loopEdgeId"] {
            block.shift_remove(key);
        }
        for pass in block.get_mut("passes").and_then(Value::as_array_mut).into_iter().flatten().filter_map(Value::as_object_mut) {
            pass.shift_remove("outputFile");
            pass.shift_remove("interruptedFrom");
        }
    }
}

/// The revisions of the sub-workflows a run froze (the wire's view of `sub_workflows`), or `None` with none. One whose record holds no
/// number (another version's) has none.
pub fn sub_workflow_revisions_of(run: &PersistedRun) -> Option<IndexMap<String, i64>> {
    let read = run.as_read.as_ref().map(|read| &read.raw()["subWorkflows"]);
    let numbered = |id: &str| read.is_none_or(|read| read[id]["revision"].is_number());
    let frozen = run.sub_workflows.iter().flatten().filter(|(id, _)| numbered(id));
    let revisions: IndexMap<_, _> = frozen.map(|(id, workflow)| (id.clone(), workflow.revision)).collect();
    (!revisions.is_empty()).then_some(revisions)
}

/// The top of a run's parent chain; a cycle ends at its last new run.
pub fn root_run<R: ?Sized>(run: &Rc<R>, id_of: impl Fn(&Rc<R>) -> String, parent_of: impl Fn(&Rc<R>) -> Option<Rc<R>>) -> Rc<R> {
    let mut root = run.clone();
    let mut seen = HashSet::from([id_of(run)]);
    while let Some(parent) = parent_of(&root).filter(|parent| seen.insert(id_of(parent))) {
        root = parent;
    }
    root
}

/// Succeeded, failed, skipped or cancelled.
pub fn is_finished_block_status(status: WorkflowBlockStatus) -> bool {
    matches!(
        status,
        WorkflowBlockStatus::Succeeded | WorkflowBlockStatus::Failed | WorkflowBlockStatus::Skipped | WorkflowBlockStatus::Cancelled
    )
}
