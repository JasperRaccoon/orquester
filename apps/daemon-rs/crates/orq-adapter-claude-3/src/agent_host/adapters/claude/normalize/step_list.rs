//! `normalize.ts` 3951–4052 and 4792–4812: the step list (`TaskCreate` / `TaskUpdate` / `TaskList`), and the legacy `TodoWrite`.
use super::ClaudeNormalizer;
use super::demux::read_string_array;
use super::state::{StepListEntry, ToolInFlight};
use indexmap::IndexSet;
use orq_adapter_claude_1::agent_host::adapters::claude::classify::{is_step_list_tool, trimmed_string};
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
    let todos = input.get("todos")?.as_array().filter(|todos| !todos.is_empty())?;
    let step = |todo: &Value| RuntimePlanStep {
        step: trimmed_string(todo.get("content")).unwrap_or_else(|| "Task".to_owned()),
        status: normalize_step_status(todo.get("status")),
    };
    Some(todos.iter().filter(|todo| todo.is_object() || todo.is_array()).map(step).collect())
}

impl ClaudeNormalizer {
    /// Fold one step-list tool's result into the list. True when the plan moved.
    pub(super) fn apply_step_list_tool_result(&self, tool: &ToolInFlight, result: Option<&Map<String, Value>>) -> bool {
        if !is_step_list_tool(&tool.tool_name) {
            return false;
        }
        let input = &tool.input;
        let mut list = self.step_list.borrow_mut();
        if tool.tool_name == "TaskList" {
            let Some(rows) = result.and_then(|result| result.get("tasks")).and_then(Value::as_array) else {
                return false;
            };
            let had_steps = !list.is_empty();
            list.clear();
            for row in rows.iter().filter_map(Value::as_object) {
                let (Some(id), Some(subject)) = (trimmed_string(row.get("id")), trimmed_string(row.get("subject"))) else {
                    continue;
                };
                let status = normalize_step_status(row.get("status"));
                let blocked_by = read_string_array(row.get("blockedBy")).into_iter().collect();
                list.insert(id.clone(), StepListEntry { id, subject, status, blocked_by });
            }
            return had_steps || !list.is_empty();
        }

        let result_id = || trimmed_string(result.and_then(|result| result.get("taskId")));
        if tool.tool_name == "TaskCreate" {
            let task = result.and_then(|result| result.get("task")).and_then(Value::as_object);
            let of_task = |key: &str| task.and_then(|task| task.get(key));
            let id = trimmed_string(of_task("id")).or_else(result_id);
            let subject = trimmed_string(of_task("subject")).or_else(|| trimmed_string(input.get("subject")));
            let (Some(id), Some(subject)) = (id, subject) else {
                return false;
            };
            let status = normalize_step_status(input.get("status").filter(|status| !status.is_null()).or_else(|| of_task("status")));
            let blocked_by: IndexSet<String> = read_string_array(input.get("blockedBy")).into_iter().collect();
            list.insert(id.clone(), StepListEntry { id, subject, status, blocked_by });
            return true;
        }

        // TaskUpdate
        let Some(task_id) = trimmed_string(input.get("taskId")).or_else(result_id) else {
            return false;
        };
        let Some(entry) = list.get_mut(&task_id) else {
            return false;
        };
        if input.get("status").and_then(Value::as_str) == Some("deleted") {
            list.shift_remove(&task_id);
            for other in list.values_mut() {
                other.blocked_by.shift_remove(&task_id);
            }
            return true;
        }
        let mut changed = false;
        if let Some(subject) = trimmed_string(input.get("subject")).filter(|subject| *subject != entry.subject) {
            entry.subject = subject;
            changed = true;
        }
        if let Some(status) = input.get("status").filter(|status| status.is_string()) {
            let status = normalize_step_status(Some(status));
            changed |= entry.status != status;
            entry.status = status;
        }
        for dependency in read_string_array(input.get("addBlockedBy")) {
            changed |= entry.blocked_by.insert(dependency);
        }
        for dependency in read_string_array(input.get("removeBlockedBy")) {
            changed |= entry.blocked_by.shift_remove(&dependency);
        }
        changed
    }

    /// The list as plan steps, each naming what blocks it.
    pub(super) fn plan_steps_from_step_list(&self) -> Vec<RuntimePlanStep> {
        let step = |entry: &StepListEntry| {
            let blocked_by: Vec<&str> = entry.blocked_by.iter().map(String::as_str).collect();
            let suffix = if blocked_by.is_empty() { String::new() } else { format!(" (blocked by #{})", blocked_by.join(", #")) };
            RuntimePlanStep { step: format!("{}{suffix}", entry.subject), status: entry.status }
        };
        self.step_list.borrow().values().map(step).collect()
    }
}
