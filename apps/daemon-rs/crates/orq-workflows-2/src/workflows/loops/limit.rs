//! Port of apps/daemon/src/workflows/loops/limit.ts
//!
//! A loop edge taken at its limit (spec 2026-11-10 §7.2): the loop-limit gate. The source block's pass has finished on the loop's handle
//! (its output kept), but its loop edge has been taken `limit` times. Instead of failing, the engine asks the person with a gate on the
//! source block (source "loop_limit"):
//!
//! - `allow` ("Allow one more loop"): the edge's limit for this run (`run.loop_limits`) goes up by one and the loop is taken;
//! - `stop` ("Stop"), or the gate expiring after the 7-day maximum: the source pass fails with error kind `loop_limit` (never retried);
//!   its `error` connection runs, else the run fails.
//!
//! The gates UI keys on these choice ids. The wait is a [`GateWait`](orq_workflows_1::workflows::contracts::GateWait) with `loop_limit` on
//! the source block, persisted with its finish.
use super::state::LoopEdge;
use orq_api_5::api_pkg::{WorkflowBlockError, WorkflowBlockErrorKind, WorkflowGateChoiceColor, WorkflowGateChoiceView, WorkflowGateCommentMode};
use serde_json::json;
use std::sync::LazyLock;

pub const LOOP_LIMIT_ALLOW: &str = "allow";
pub const LOOP_LIMIT_STOP: &str = "stop";

/// The loop-limit gate's choices (§7.2).
pub static LOOP_LIMIT_CHOICES: LazyLock<Vec<WorkflowGateChoiceView>> = LazyLock::new(|| {
    let choice = |id: &str, label: &str, color| WorkflowGateChoiceView {
        id: id.into(),
        label: label.into(),
        color: Some(color),
        comment: WorkflowGateCommentMode::None,
        origin: rt::Origin::new(),
    };
    vec![
        choice(LOOP_LIMIT_ALLOW, "Allow one more loop", WorkflowGateChoiceColor::Primary),
        choice(LOOP_LIMIT_STOP, "Stop", WorkflowGateChoiceColor::Danger),
    ]
});

/// `Omit<LoopLimitInput, "edge">`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LoopLimitFacts {
    pub source_name: String,
    pub target_name: String,
    pub limit: i64,
}

/// The loop at its limit.
#[derive(Clone, Debug, PartialEq)]
pub struct LoopLimitInput {
    pub edge: LoopEdge,
    pub facts: LoopLimitFacts,
}

rt::string_enum! {
    /// How a loop-limit gate ended without another loop.
    pub enum LoopLimitEnd { Stopped = "stopped", Expired = "expired" }
}

fn loops(limit: i64) -> String {
    format!("{limit} loop{}", if limit == 1 { "" } else { "s" })
}

/// The gate's question: "<source> → <target> reached its limit (N)."
pub fn loop_limit_question(input: &LoopLimitFacts) -> String {
    format!("{} → {} reached its limit ({}).", input.source_name, input.target_name, input.limit)
}

/// The gate's details: what each choice does.
pub fn loop_limit_details(input: &LoopLimitFacts, has_error_edge: bool) -> String {
    let (source, target, loops) = (&input.source_name, &input.target_name, loops(input.limit));
    let fails = if has_error_edge { format!("{source} fails and its error connection runs") } else { format!("{source} fails, and with it the run") };
    format!(
        "The loop back to {target} already ran {loops}. **Allow one more loop** runs {target} again once more; **Stop** ends the loop: {fails}."
    )
}

/// The source pass's failure when the person stops the loop, or nobody decided in time.
pub fn loop_limit_error(input: &LoopLimitInput, how: LoopLimitEnd) -> WorkflowBlockError {
    let LoopLimitFacts { source_name, target_name, limit } = &input.facts;
    let head = format!("{source_name} → {target_name} reached its limit ({})", loops(*limit));
    let message = match how {
        LoopLimitEnd::Stopped => format!("{head}; stopped."),
        LoopLimitEnd::Expired => format!("{head}; nobody decided to allow another loop in time."),
    };
    let detail = Some(json!({ "edgeId": input.edge.id, "limit": limit }));
    WorkflowBlockError { detail, ..WorkflowBlockError::new(WorkflowBlockErrorKind::LoopLimit, message) }
}
