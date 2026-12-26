//! Port of apps/daemon/src/agent-host/adapters/claude/workflow-history.ts
//!
//! Claude adapter: a resumed thread's `Workflow` runs, read back from what the CLI left on disk (spec §4.1 `readThread`, fixtures README
//! observation 24).
//!
//! A resume replays nothing onto the stream, and the transcript holds only the `Workflow` call and its launch text: the run's roster and its
//! agents' conversations live beside it, in the run snapshot the CLI writes when the run ends (`<session>/workflows/<runId>.json`) and the
//! run's transcript directory (`<session>/subagents/workflows/<runId>/`). This module reads them into one [`WorkflowHistoryRun`] per call,
//! which rides the turn's items into `project_claude_history`.
//!
//! The paths are rebuilt from the session's own transcript location, never taken from the launch text: that names the home of the account
//! that ran it, which may be gone (a thread moved to another account).
use orq_api_agent_chat_13::api_pkg::agent_chat::{RuntimeTaskStatus, TaskRunHandles, TaskWorkflowPhase};
use rt::json::Value;
use serde::{Deserialize, Serialize};

/// The `type` of the synthetic turn item that carries one run.
pub const WORKFLOW_HISTORY_ITEM_TYPE: &str = WorkflowHistoryItemType::WorkflowRun.as_str();

rt::string_enum! {
    /// [`WorkflowHistoryRun`]'s `type`.
    pub enum WorkflowHistoryItemType { WorkflowRun = "orquester.workflow_run" }
}

rt::string_enum! {
    /// How a run ended; `Stopped` too when nothing on disk says.
    pub enum WorkflowHistoryStatus { Completed = "completed", Failed = "failed", Stopped = "stopped" }
}

/// One agent slot of a finished (or abandoned) run.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowHistoryAgent {
    pub index: i64,
    pub label: String,
    pub status: RuntimeTaskStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub phase_index: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub phase_title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attempt: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tokens: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_calls: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<i64>,
    /// The last attempt's `user`/`assistant` transcript records, in order.
    pub records: Vec<Value>,
}

/// One run, as a turn item: `rt::json::to_value(&run)` going in, serde coming out where `type` is [`WORKFLOW_HISTORY_ITEM_TYPE`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowHistoryRun {
    pub r#type: WorkflowHistoryItemType,
    pub task_id: String,
    pub tool_use_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workflow_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub script: Option<String>,
    pub run_handles: TaskRunHandles,
    pub status: WorkflowHistoryStatus,
    pub phases: Vec<TaskWorkflowPhase>,
    pub agents: Vec<WorkflowHistoryAgent>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tokens: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_calls: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<i64>,
}

/// What the `Workflow` tool's result text says about its launch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkflowLaunchText {
    pub task_id: String,
    pub run_id: String,
    pub summary: Option<String>,
}

/// [`read_workflow_history_run`]'s argument.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReadWorkflowHistoryRunInput {
    /// `<configDir>/projects`.
    pub projects_dir: String,
    /// `<projects>/<project>/<sessionId>`.
    pub session_dir: String,
    pub tool_use_id: String,
    pub launch: WorkflowLaunchText,
}

/// Read one run. Neither the session nor anything read beneath it may resolve outside `projects_dir`. A run with neither a snapshot nor a
/// journal yields only its coordinator. Never fails.
pub async fn read_workflow_history_run(input: ReadWorkflowHistoryRunInput) -> WorkflowHistoryRun {
    todo!()
}

/// One entry of [`workflow_launches_in`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkflowLaunchCall {
    pub tool_use_id: String,
    pub launch: WorkflowLaunchText,
}

/// Every `Workflow` launch in a resumed session's messages, as the call id and its launch text: the tool's `tool_use` names it, its
/// `tool_result` text says which run it started.
///
/// `messages` gives the `message` FIELD of each session row (the API message, `{ role, content }`), all TS reads of one; a row without one
/// is left out: `rows.iter().filter_map(|row| row.message.as_ref())`.
pub fn workflow_launches_in<'a>(messages: impl IntoIterator<Item = &'a Value>) -> Vec<WorkflowLaunchCall> {
    todo!()
}
