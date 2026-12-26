//! `normalize.ts` 3951–4052 and 4792–4812: the step list (`TaskCreate` / `TaskUpdate` / `TaskList`), and the legacy `TodoWrite`.
use super::ClaudeNormalizer;
use super::state::ToolInFlight;
use orq_api_agent_chat_13::api_pkg::agent_chat::{RuntimePlanStep, RuntimePlanStepStatus};
use rt::json::{Map, Value};

/// `completed`, `in_progress`, and anything else `pending`.
fn normalize_step_status(value: Option<&Value>) -> RuntimePlanStepStatus {
    match value.and_then(Value::as_str) {
        Some("completed") => RuntimePlanStepStatus::Completed,
        Some("in_progress") => RuntimePlanStepStatus::InProgress,
        _ => RuntimePlanStepStatus::Pending,
    }
}

/// The plan in a `TodoWrite` input; `None` when it lists nothing.
pub(super) fn extract_plan_steps_from_todo_input(input: &Map<String, Value>) -> Option<Vec<RuntimePlanStep>> {
    todo!()
}

impl ClaudeNormalizer {
    /// Fold one step-list tool's result into the list. True when the plan moved.
    pub(super) fn apply_step_list_tool_result(&self, tool: &ToolInFlight, result: Option<&Map<String, Value>>) -> bool {
        todo!()
    }

    /// The list as plan steps, each naming what blocks it.
    pub(super) fn plan_steps_from_step_list(&self) -> Vec<RuntimePlanStep> {
        todo!()
    }
}
