//! Port of apps/daemon/src/agent-host/adapters/claude/workflow.ts
//!
//! Claude adapter: the `Workflow` tool's run, read off the wire (spec §4.2 task linkage, §7.6 roster).
//!
//! A workflow is ONE background task on the SDK channel (`task_type: "local_workflow"`): the CLI runs the script's agents itself and never
//! forwards their conversation on stdout. What it does send is a snapshot of every agent slot on the coordinator's `task_progress`: the
//! `workflow_progress` array, emitted by CLI 2.1.285 but absent from `sdk.d.ts` 0.3.278 (fixtures 17–19). This module reads that array, the
//! `Workflow` tool's own result (which names the run's transcript directory), and the agents' transcript records, into plain values; the
//! normaliser turns them into `task.*` rows and owned items.
//!
//! Member identity is `<coordinatorTaskId>:wf:<index>`: the slot index is stable across retries, where the CLI's `agentId` is per attempt
//! (it names the attempt's transcript file instead). The client's roster fold and spawn grouping key on exactly this shape.
//!
//! *T3: `ClaudeAdapter.ts:1378-1484` parses the same array.*
use orq_api_agent_chat_13::api_pkg::agent_chat::{RuntimeTaskStatus, TaskRunHandles, TaskWorkflowPhase};
use rt::json::{Map, Value};

/// The coordinator's SDK task type.
pub const WORKFLOW_TASK_TYPE: &str = "local_workflow";
/// The task type this adapter stamps on a workflow's member rows.
pub const WORKFLOW_MEMBER_TASK_TYPE: &str = "workflow_agent";

/// One agent slot of a `workflow_progress` snapshot.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct WorkflowAgentEntry {
    pub index: i64,
    pub label: String,
    pub state: String,
    pub phase_index: Option<i64>,
    pub phase_title: Option<String>,
    /// The attempt's own id: it names `agent-<agentId>.jsonl` in the run's transcript directory.
    pub agent_id: Option<String>,
    pub model: Option<String>,
    pub attempt: Option<i64>,
    pub started_at: Option<f64>,
    pub last_tool_name: Option<String>,
    pub last_tool_summary: Option<String>,
    pub prompt_preview: Option<String>,
    pub tokens: Option<i64>,
    pub tool_calls: Option<i64>,
    pub duration_ms: Option<i64>,
    pub result_preview: Option<String>,
    pub error: Option<String>,
    pub skipped: Option<bool>,
    pub blocked: Option<bool>,
}

/// What [`parse_workflow_progress`] reads, each list by ascending index.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct WorkflowProgressSnapshot {
    pub phases: Vec<TaskWorkflowPhase>,
    pub agents: Vec<WorkflowAgentEntry>,
}

/// The `workflow_progress` array of a `task_progress` frame, or `None` when the frame carries none: the CLI leaves it out of every frame
/// that only moved a counter, sending the whole snapshot at most every 10 s and on every state change. Entries are deduplicated by index
/// (the CLI merges by `type:index`, a retry replacing its slot) and `workflow_log` entries, which never reach the wire, are ignored.
pub fn parse_workflow_progress(message: &Value) -> Option<WorkflowProgressSnapshot> {
    todo!()
}

/// A slot's state in the shared vocabulary. The CLI's states are `start | progress | done | error`: `start` is queued until the agent has a
/// `started_at`, a user's skip is an `error` marked `skipped`, and an unknown state reads as running once the agent has started.
pub fn workflow_agent_status(entry: &WorkflowAgentEntry) -> RuntimeTaskStatus {
    todo!()
}

/// Completed, failed or cancelled.
pub fn is_terminal_task_status(status: RuntimeTaskStatus) -> bool {
    matches!(status, RuntimeTaskStatus::Completed | RuntimeTaskStatus::Failed | RuntimeTaskStatus::Cancelled)
}

/// The member row id of one slot: the shape the client's roster and spawn grouping key on.
pub fn workflow_member_task_id(coordinator_task_id: &str, index: i64) -> String {
    format!("{coordinator_task_id}:wf:{index}")
}

/// What a member row says changed, as a string: a snapshot repeats EVERY slot on every tick, and re-emitting the unchanged ones would write
/// a roster row per slot per tick into the log (T3 `ClaudeAdapter.ts:439-445`).
pub fn workflow_agent_fingerprint(entry: &WorkflowAgentEntry) -> String {
    todo!()
}

/// The `Workflow` tool's immediate result: which task is the run, and where it writes.
#[derive(Clone, Debug, PartialEq)]
pub struct WorkflowLaunch {
    pub task_id: String,
    pub run_handles: TaskRunHandles,
}

/// Read the `Workflow` tool's `tool_use_result` (`{status: "async_launched", taskId, runId, transcriptDir, scriptPath, …}`, fixture 17).
/// Only local runs carry a transcript directory this host can read; a `sessionUrl` is kept only when it is an http(s) URL.
pub fn parse_workflow_launch(result: Option<&Map<String, Value>>) -> Option<WorkflowLaunch> {
    todo!()
}

/// The task a workflow agent was given, out of its transcript's first `user` record: the whole of it, where `prompt_preview` is a preview.
/// `None` for any other record.
pub fn workflow_agent_prompt_of(record: &Value) -> Option<String> {
    todo!()
}
