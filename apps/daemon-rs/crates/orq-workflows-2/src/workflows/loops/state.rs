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
use crate::workflows::run_context::is_finished_block_status;
use orq_api_5::api_pkg::{
    ExpressionLoopContext, Workflow, WorkflowBlockError, WorkflowBlockErrorKind, WorkflowBlockPass, WorkflowBlockRun, WorkflowBlockStatus,
    WorkflowNode, is_loop_edge, loop_edge_from, loop_reset_set,
};
use orq_config_3::config_pkg::{WorkflowEdge, WorkflowEdgeLoop, WorkflowNodeConfig};
use orq_workflows_1::workflows::contracts::{NodeLoopContext, PersistedBlockPass, PersistedBlockState, PersistedRun, WaitingOn};
use rt::json::Value;
use rt::str16;
use std::ops::Deref;

/// Feedback longer than this (UTF-16 units) is cut (a gate comment has no limit of its own).
const MAX_FEEDBACK_CHARS: usize = 8_000;

const INTERRUPTED_MESSAGE: &str = "A loop ran this block again before it finished.";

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
    let handle = handle.filter(|handle| *handle != "error")?;
    LoopEdge::of(loop_edge_from(def, node_id, handle)?)
}

/// How many times the loop edge was taken in this run.
pub fn loop_count(run: &PersistedRun, edge_id: &str) -> i64 {
    run.loop_counters.as_ref().and_then(|counters| counters.get(edge_id)).copied().unwrap_or(0).max(0)
}

/// The edge's limit for this run: `maxLoops`, unless the run raised it (`loop_limits`).
pub fn loop_limit(run: &PersistedRun, edge: &LoopEdge) -> i64 {
    let raised = run.loop_limits.as_ref().and_then(|limits| limits.get(&edge.id)).copied();
    raised.unwrap_or(0).max(edge.r#loop.max_loops)
}

fn clip_feedback(text: &str) -> Option<String> {
    let trimmed = str16::trim(text);
    if trimmed.is_empty() {
        return None;
    }
    if str16::len(trimmed) > MAX_FEEDBACK_CHARS {
        return Some(format!("{}…", str16::slice(trimmed, 0, MAX_FEEDBACK_CHARS as i64)));
    }
    Some(trimmed.to_owned())
}

/// The feedback a loop edge carries into its target's next pass (§7.2): an agent's report `summary` (the pass's `report`, else its output's
/// `summary`), a gate decision's choice label and comment, nothing for If / Switch or any other block.
pub fn loop_feedback_of(source: &WorkflowNode, block: &PersistedBlockState, output: Option<&Value>) -> Option<String> {
    let read = |key: &str| output.and_then(|output| output.get(key)).and_then(Value::as_str);
    match &source.config {
        WorkflowNodeConfig::Agent(_) => clip_feedback(block.report.as_ref().map(|report| report.summary.as_str()).or_else(|| read("summary"))?),
        WorkflowNodeConfig::Gate(config) => {
            let choice = read("choice")?;
            let declared = config.choices.iter().find(|declared| declared.id == choice).map(|declared| str16::trim(&declared.label));
            let label = declared.filter(|label| !label.is_empty()).unwrap_or(choice);
            let comment = read("comment").map(str16::trim).unwrap_or_default();
            if comment.is_empty() { clip_feedback(label) } else { clip_feedback(&format!("{label}: {comment}")) }
        }
        _ => None,
    }
}

/// A wait whose side effect outlives the engine: a stopped pass must still stop it (after a restart too).
fn needs_cleanup(waiting_on: &WaitingOn) -> bool {
    !matches!(waiting_on.kind(), "timer" | "http")
}

/// Whether the block did anything in its current pass (pending, or queued before its first attempt, did not).
fn ran_this_pass(block: &PersistedBlockState) -> bool {
    match block.status {
        WorkflowBlockStatus::Pending => false,
        WorkflowBlockStatus::Queued => block.started_at.is_some(),
        _ => true,
    }
}

/// The block's current pass as an archived record.
fn archive(state: &PersistedBlockState, now: &str) -> PersistedBlockPass {
    let block = state.block.clone();
    let mut keys = state.keys_in_order(&[]);
    keys.retain(|key| !["nodeId", "name", "type", "passes", "waitingOn", "passAttemptBase", "loopEdgeId"].contains(&&**key));
    // The first pass has no `pass` of its own: it is added.
    if !keys.iter().any(|key| key == "pass") {
        keys.push("pass".into());
    }
    let mut pass = PersistedBlockPass {
        pass: WorkflowBlockPass {
            status: block.status,
            attempt: block.attempt,
            queued_at: block.queued_at,
            started_at: block.started_at,
            ended_at: block.ended_at,
            output: block.output,
            output_truncated: block.output_truncated,
            handle: block.handle,
            error: block.error,
            warnings: block.warnings,
            selection: block.selection,
            hops: block.hops,
            session_id: block.session_id,
            activity: block.activity,
            logs: block.logs,
            waiting_until: block.waiting_until,
            child_run_id: block.child_run_id,
            pinned: block.pinned,
            report: block.report,
            gate_id: block.gate_id,
            pass: block.pass.unwrap_or(1),
            loop_feedback: block.loop_feedback,
            session_note: block.session_note,
            extra: block.extra,
            origin: block.origin,
        },
        output_file: state.output_file.clone(),
        interrupted_from: None,
    };
    if !is_finished_block_status(block.status) {
        pass.status = WorkflowBlockStatus::Cancelled;
        pass.error = Some(WorkflowBlockError::new(WorkflowBlockErrorKind::Interrupted, INTERRUPTED_MESSAGE));
        pass.ended_at = Some(now.to_owned());
        pass.activity = None;
        pass.waiting_until = None;
        pass.interrupted_from = state.waiting_on.clone().filter(needs_cleanup);
        keys.retain(|key| key != "activity" && key != "waitingUntil");
        for key in ["error", "endedAt", "interruptedFrom"] {
            if !keys.iter().any(|kept| kept == key) {
                keys.push(key.into());
            }
        }
    }
    pass.origin = pass.origin.in_order(keys);
    pass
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
    let LoopResetInput { run, def, edge, source_id, in_flight, feedback, now } = input;
    let count = loop_count(run, &edge.id) + 1;
    let counters = run.loop_counters.get_or_insert_default();
    counters.insert(edge.id.clone(), count);
    let set = loop_reset_set(def, &edge.target);
    // An outer loop gives the loops inside what it runs again a fresh budget.
    for other in def.edges.iter().filter(|other| other.id != edge.id && is_loop_edge(*other)) {
        if set.contains(&other.source) && set.contains(&other.target) {
            counters.shift_remove(&other.id);
        }
    }
    let rest = def.nodes.iter().map(|node| &node.id).filter(|id| **id != edge.target && set.contains(*id));
    let mut result = LoopReset::default();
    for id in std::iter::once(&edge.target).chain(rest) {
        let Some(block) = run.blocks.get_mut(id) else { continue };
        result.reset.push(id.clone());
        let executing = in_flight.contains(id) && id != source_id;
        if executing {
            result.interrupt.push(id.clone());
        }
        if ran_this_pass(block) {
            let archived = archive(block, now);
            if !is_finished_block_status(block.status) {
                result.unfinished.push(id.clone());
            }
            let mut next = WorkflowBlockRun::new(&block.node_id, &block.name, block.r#type, WorkflowBlockStatus::Pending);
            next.pass = Some(block.pass.unwrap_or(1) + 1);
            let mut passes = block.passes.take().unwrap_or_default();
            passes.push(archived);
            let pass_attempt_base = Some(storage_attempt(block, None));
            *block = PersistedBlockState { passes: Some(passes), pass_attempt_base, ..next.into() };
        } else {
            // It has not run in this pass: it keeps the pass, re-waiting for its inputs.
            if executing {
                block.status = WorkflowBlockStatus::Pending;
            }
            block.queued_at = None;
        }
        block.loop_edge_id = Some(edge.id.clone());
        block.loop_feedback = if *id == edge.target { feedback.clone() } else { None };
        block.note_keys(&[]);
    }
    result
}

/// Where the newest archived pass still waiting to be stopped is, if any (a block has at most one).
fn interrupted_pass(block: &PersistedBlockState) -> Option<usize> {
    block.passes.as_ref()?.iter().rposition(|pass| pass.interrupted_from.is_some())
}

/// The pass a stale execution of a block left to settle: its `interrupted_from` marker, cleared. False when there was none.
pub fn settle_interrupted_pass(block: Option<&mut PersistedBlockState>) -> bool {
    let Some(block) = block else { return false };
    let Some(index) = interrupted_pass(block) else { return false };
    if let Some(pass) = block.passes.as_mut().and_then(|passes| passes.get_mut(index)) {
        pass.interrupted_from = None;
    }
    true
}

/// One of [`pending_interruptions`].
#[derive(Clone, Debug, PartialEq)]
pub struct PendingInterruption {
    pub node_id: String,
    pub pass: PersistedBlockPass,
}

/// Every block with a pass a loop stopped whose stopping a restart cut short: its wait to stop now.
pub fn pending_interruptions(run: &PersistedRun) -> Vec<PendingInterruption> {
    let pending = |(node_id, block): (&String, &PersistedBlockState)| {
        let pass = block.passes.as_ref()?.get(interrupted_pass(block)?)?.clone();
        Some(PendingInterruption { node_id: node_id.clone(), pass })
    };
    run.blocks.iter().filter_map(pending).collect()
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
    let pass = block.pass.unwrap_or(1);
    let edge_id = block.loop_edge_id.as_ref().filter(|_| pass >= 2)?;
    let edge = LoopEdge::of(def.edges.iter().find(|candidate| candidate.id == *edge_id)?)?;
    let name = |id: &str| def.nodes.iter().rfind(|node| node.id == id).map_or(id, |node| &node.name).to_owned();
    let target = edge.target == block.node_id;
    Some(NodeLoopContext {
        pass,
        loop_pass: (loop_count(run, &edge.id) + 1).max(2),
        max_passes: loop_limit(run, &edge) + 1,
        session: edge.r#loop.session,
        target,
        source_name: name(&edge.source),
        target_name: name(&edge.target),
        feedback: block.loop_feedback.clone().filter(|_| target),
        previous: latest_pass(block).map(public_pass),
        edge_id: edge.edge.id,
    })
}

/// A block's `loop` expression namespace: `{ pass }`, plus `feedback` on a target's later pass. A persisted block derefs to what it takes.
pub fn loop_namespace(block: Option<&WorkflowBlockRun>) -> ExpressionLoopContext {
    ExpressionLoopContext { pass: block.and_then(|block| block.pass).unwrap_or(1), feedback: block.and_then(|block| block.loop_feedback.clone()) }
}
