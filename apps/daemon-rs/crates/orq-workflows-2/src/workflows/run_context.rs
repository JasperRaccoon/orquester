//! Port of apps/daemon/src/workflows/run-context.ts
//!
//! The engine's pure helpers: limits, per-type timeouts, output capping, the run views that cross the wire, the live inputs of a block, and a
//! resumable wall-clock sleep (spec §3.2, §5.8, §5.9).
use indexmap::IndexMap;
use orq_api_5::api_pkg::{
    WORKFLOW_LIMITS, WorkflowBlockRun, WorkflowBlockStatus, WorkflowErrorCode, WorkflowInputError, WorkflowNode, WorkflowProblem, WorkflowRun,
    WorkflowRunSummary,
};
use orq_workflows_1::workflows::contracts::{Clock, PersistedBlockState, PersistedRun};
use rt::abort::AbortSignal;
use rt::date::Date;
use rt::json::{self, Map, Value};
use rt::{ErrorClass, Promise};
use std::borrow::Cow;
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

/// A block's timeout in ms, its type's default and maximum applied (§5.9); infinite for none.
pub fn block_timeout_ms(node: &WorkflowNode) -> f64 {
    todo!("{}", node.id)
}

/// How many times a block may run: 1 to 10.
pub fn max_tries_of(node: &WorkflowNode) -> i64 {
    todo!("{}", node.id)
}

/// The wait before a retry, in ms (at most an hour).
pub fn retry_delay_ms(node: &WorkflowNode) -> f64 {
    todo!("{}", node.id)
}

// Waiting on the wall clock

/// Resolves true once the wall clock reaches `until`, false when `signal` aborts first. Armed at once. Re-arms in steps of at most a minute
/// and reads the clock each time: a restart or a clock jump never stretches a deadline.
pub fn sleep_until(clock: &Rc<dyn Clock>, until: Date, signal: &AbortSignal) -> Promise<bool> {
    todo!("{} {} {}", clock.now().get_time(), until.get_time(), signal.aborted())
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
    todo!("{} {max_bytes}", value.is_null())
}

// Views

/// Summary fields shared by the engine's events and the persisted run index: this build's fields only, never the record's unknown keys.
pub fn to_run_summary(run: &PersistedRun) -> WorkflowRunSummary {
    todo!("{}", run.id)
}

/// A block as it crosses the wire: no `waiting_on`, no output file paths, no loop bookkeeping.
pub fn public_block(block: &PersistedBlockState) -> WorkflowBlockRun {
    todo!("{}", block.node_id)
}

/// A run as it crosses the wire.
pub fn public_run(run: &PersistedRun) -> WorkflowRun {
    todo!("{}", run.id)
}

/// The revisions of the sub-workflows a run froze (the wire's view of `sub_workflows`), or `None` with none.
pub fn sub_workflow_revisions_of(run: &PersistedRun) -> Option<IndexMap<String, i64>> {
    let frozen = run.sub_workflows.as_ref().filter(|frozen| !frozen.is_empty())?;
    Some(frozen.iter().map(|(id, workflow)| (id.clone(), workflow.revision)).collect())
}

/// Succeeded, failed, skipped or cancelled.
pub fn is_finished_block_status(status: WorkflowBlockStatus) -> bool {
    matches!(
        status,
        WorkflowBlockStatus::Succeeded | WorkflowBlockStatus::Failed | WorkflowBlockStatus::Skipped | WorkflowBlockStatus::Cancelled
    )
}
