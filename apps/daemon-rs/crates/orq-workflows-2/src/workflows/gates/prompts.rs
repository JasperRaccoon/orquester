//! Port of apps/daemon/src/workflows/gates/prompts.ts
//!
//! Gates (spec 2026-11-10 §6.3): what an agent decider is told. The reviewer agent's prompt is its decider prompt plus the gate section:
//! the question and details as the gate's record holds them (rendered, secrets redacted: the reviewer never sees a secret the person does
//! not), framed as untrusted data like any copied value in an agent prompt; everything else in the section is literal text, escaped for
//! both of the agent prompt's passes. The launcher's message is plain text built from the same record (a chat turn has no template
//! passes), its question and details framed the same way: they reach an interactive chat's user turn, so they must never read as its
//! user's instructions.
use super::decider_agent::ReviewerDecider;
use orq_api_5::api_pkg::{AgentPrompt, WorkflowGateState};

/// Text that renders to itself through the agent prompt's `{{…}}` pass and its `{variables}` pass.
pub fn literal(text: &str) -> String {
    todo!("{text}")
}

/// The reviewer agent's prompt: the decider prompt, then the gate section (§6.3). `frame_id`: 6 random bytes in hex when `None`.
pub fn reviewer_prompt(
    decider: &ReviewerDecider,
    gate: &WorkflowGateState,
    workflow_name: &str,
    max_minutes: i64,
    frame_id: Option<&str>,
) -> AgentPrompt {
    todo!("{decider:?} {} {workflow_name} {max_minutes} {frame_id:?}", gate.gate_id)
}

/// The one reminder after a turn that settled without a decision.
pub fn reviewer_reminder(gate: &WorkflowGateState) -> AgentPrompt {
    todo!("{}", gate.gate_id)
}

/// [`launcher_message`]'s input.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LauncherMessageInput {
    pub workflow_name: String,
    pub root_run_id: String,
    pub root_workflow_name: Option<String>,
    pub max_minutes: i64,
}

/// The queued message to the chat that launched the run (§6.3). `frame_id`: 6 random bytes in hex when `None`.
pub fn launcher_message(gate: &WorkflowGateState, input: &LauncherMessageInput, frame_id: Option<&str>) -> String {
    todo!("{} {input:?} {frame_id:?}", gate.gate_id)
}
