//! Port of apps/daemon/src/workflows/loops/state.ts
//!
//! Bounded loop edges: the run-state side (spec 2026-11-10 §7.2, §7.5). Pure functions over a run and its frozen definition. Taking a loop
//! edge is ONE synchronous mutation of the run (the counter, every reset block's new pass and its archived previous pass, the target's
//! feedback), made before the engine saves and before it stops anything still running, so `run.json` never holds a source finished on a
//! loop handle with its loop not taken (restart safety).
//!
//! Attempts: `block.attempt` counts within a pass (retry policy, `{{ run.attempt }}`); storage (attempt directories, output files, a Run
//! workflow block's child-run id) uses `pass_attempt_base + attempt` ([`storage_attempt`]), so pass 2 never re-binds pass 1's child run.
use indexmap::IndexSet;
use orq_api_5::api_pkg::{ExpressionLoopContext, Workflow, WorkflowBlockPass, WorkflowBlockRun, WorkflowNode};
use orq_config_3::config_pkg::{WorkflowEdge, WorkflowEdgeLoop};
use orq_workflows_1::workflows::contracts::{NodeLoopContext, PersistedBlockPass, PersistedBlockState, PersistedRun};
use rt::json::Value;
use std::ops::Deref;

/// `WorkflowEdge & { loop }`: a connection known to be a loop edge. Derefs to the connection; `r#loop` is its loop.
#[derive(Clone, Debug, PartialEq)]
pub struct LoopEdge {
    pub edge: WorkflowEdge,
    pub r#loop: WorkflowEdgeLoop,
}
impl LoopEdge {
    /// The connection, when it is a loop edge.
    pub fn of(edge: &WorkflowEdge) -> Option<Self> {
        Some(Self { r#loop: edge.r#loop.clone()?, edge: edge.clone() })
    }
}
impl Deref for LoopEdge {
    type Target = WorkflowEdge;
    fn deref(&self) -> &WorkflowEdge {
        &self.edge
    }
}

/// The storage key of an attempt (`None`: the block's own) of the block's current pass (see the module's notes).
pub fn storage_attempt(block: &PersistedBlockState, attempt: Option<i64>) -> i64 {
    block.pass_attempt_base.unwrap_or(0) + attempt.unwrap_or(block.attempt)
}

/// The loop edge a block that finished on `handle` takes, if that handle carries one (never `error`).
pub fn loop_edge_taken(def: &Workflow, node_id: &str, handle: Option<&str>) -> Option<LoopEdge> {
    todo!("{} {node_id} {handle:?}", def.id)
}

/// How many times the loop edge was taken in this run.
pub fn loop_count(run: &PersistedRun, edge_id: &str) -> i64 {
    todo!("{} {edge_id}", run.id)
}

/// The edge's limit for this run: `maxLoops`, unless the run raised it (`loop_limits`).
pub fn loop_limit(run: &PersistedRun, edge: &LoopEdge) -> i64 {
    todo!("{} {}", run.id, edge.id)
}

/// The feedback a loop edge carries into its target's next pass (§7.2): an agent's report `summary` (the pass's `report`, else its output's
/// `summary`), a gate decision's choice label and comment, nothing for If / Switch or any other block.
pub fn loop_feedback_of(source: &WorkflowNode, block: &PersistedBlockState, output: Option<&Value>) -> Option<String> {
    todo!("{} {} {}", source.id, block.node_id, output.is_some())
}

/// [`apply_loop_reset`]'s answer: node ids.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LoopReset {
    /// The reset set (target first, then the definition's order).
    pub reset: Vec<String>,
    /// Blocks of the set still executing (the source excluded): the engine stops each. Their run records are always new ones, so the
    /// engine ends their execution's ownership here (TS tells a stale execution by its block object).
    pub interrupt: Vec<String>,
    /// Blocks whose archived pass had not finished: their latest output is gone.
    pub unfinished: Vec<String>,
}

/// [`apply_loop_reset`]'s input.
#[derive(Debug)]
pub struct LoopResetInput<'a> {
    pub run: &'a mut PersistedRun,
    pub def: &'a Workflow,
    pub edge: &'a LoopEdge,
    /// The block that took the edge (its execution is ending: never interrupted).
    pub source_id: &'a str,
    /// Blocks executing now (the engine's in-flight set).
    pub in_flight: &'a IndexSet<String>,
    pub feedback: Option<String>,
    pub now: &'a str,
}

/// Take a loop edge whose count is under its limit (§7.2): count it, give every block of its reset set a new pass (archiving the one it
/// had), reset the counters of loops nested inside the set, and hand the target its feedback. Mutates `run`; the caller saves and then
/// stops `interrupt`.
pub fn apply_loop_reset(input: LoopResetInput<'_>) -> LoopReset {
    todo!("{input:?}")
}

/// The pass a stale execution of a block left to settle: its `interrupted_from` marker, cleared. False when there was none.
pub fn settle_interrupted_pass(block: Option<&mut PersistedBlockState>) -> bool {
    todo!("{}", block.is_some())
}

/// One of [`pending_interruptions`].
#[derive(Clone, Debug, PartialEq)]
pub struct PendingInterruption {
    pub node_id: String,
    pub pass: PersistedBlockPass,
}

/// Every block with a pass a loop stopped whose stopping a restart cut short: its wait to stop now.
pub fn pending_interruptions(run: &PersistedRun) -> Vec<PendingInterruption> {
    todo!("{}", run.id)
}

/// The block's latest archived pass (what `nodes.<Name>` reads while the block waits for its next one).
pub fn latest_pass(block: &PersistedBlockState) -> Option<&PersistedBlockPass> {
    block.passes.as_ref()?.last()
}

/// An archived pass as it crosses the wire: no output file path, no interruption marker.
pub fn public_pass(pass: &PersistedBlockPass) -> WorkflowBlockPass {
    pass.pass.clone()
}

/// What the block's executor learns of the loop that ran it again (from pass 2 on).
pub fn node_loop_context(run: &PersistedRun, def: &Workflow, block: &PersistedBlockState) -> Option<NodeLoopContext> {
    todo!("{} {} {}", run.id, def.id, block.node_id)
}

/// A block's `loop` expression namespace: `{ pass }`, plus `feedback` on a target's later pass. A persisted block derefs to what it takes.
pub fn loop_namespace(block: Option<&WorkflowBlockRun>) -> ExpressionLoopContext {
    ExpressionLoopContext { pass: block.and_then(|block| block.pass).unwrap_or(1), feedback: block.and_then(|block| block.loop_feedback.clone()) }
}
