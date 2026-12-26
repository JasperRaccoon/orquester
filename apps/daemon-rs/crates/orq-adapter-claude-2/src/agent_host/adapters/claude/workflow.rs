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
use indexmap::IndexMap;
use orq_api_agent_chat_13::api_pkg::agent_chat::{RuntimeTaskStatus, TaskRunHandles, TaskWorkflowPhase};
use rt::json::{self, Map, Value};
use rt::str16;

/// The coordinator's SDK task type.
pub const WORKFLOW_TASK_TYPE: &str = "local_workflow";
/// The task type this adapter stamps on a workflow's member rows.
pub const WORKFLOW_MEMBER_TASK_TYPE: &str = "workflow_agent";

/// Bounds on one snapshot, so a malformed frame cannot grow the roster without limit.
const MAX_WORKFLOW_PHASES: usize = 64;
const MAX_WORKFLOW_AGENTS: usize = 1000;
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

/// The string `value` is, as it is written, unless it is blank.
pub(super) fn as_text(value: Option<&Value>) -> Option<String> {
    value?.as_str().filter(|text| !str16::trim(text).is_empty()).map(str::to_owned)
}

pub(super) fn as_count(value: Option<&Value>) -> Option<i64> {
    json::int(value?).filter(|n| *n >= 0)
}

/// An attempt's id becomes a file name: nothing but the CLI's own id alphabet.
pub(super) fn is_safe_id(id: &str) -> bool {
    rt::re!(r"^[A-Za-z0-9_-]+$").test(id)
}
/// The `workflow_progress` array of a `task_progress` frame, or `None` when the frame carries none: the CLI leaves it out of every frame
/// that only moved a counter, sending the whole snapshot at most every 10 s and on every state change. Entries are deduplicated by index
/// (the CLI merges by `type:index`, a retry replacing its slot) and `workflow_log` entries, which never reach the wire, are ignored.
pub fn parse_workflow_progress(message: &Value) -> Option<WorkflowProgressSnapshot> {
    let raw = json::get_array(message, &["workflow_progress"])?;
    let mut phases: IndexMap<i64, TaskWorkflowPhase> = IndexMap::new();
    let mut agents: IndexMap<i64, WorkflowAgentEntry> = IndexMap::new();
    for entry in raw.iter().filter_map(Value::as_object) {
        let Some(index) = as_count(entry.get("index")) else {
            continue;
        };
        let text = |key: &str| as_text(entry.get(key));
        let count = |key: &str| as_count(entry.get(key));
        let flag = |key: &str| (entry.get(key) == Some(&Value::Bool(true))).then_some(true);
        match entry.get("type").and_then(Value::as_str) {
            Some("workflow_phase") => {
                if let Some(title) = text("title")
                    && (phases.contains_key(&index) || phases.len() < MAX_WORKFLOW_PHASES)
                {
                    phases.insert(index, TaskWorkflowPhase { index, title, origin: rt::Origin::new() });
                }
            }
            Some("workflow_agent") if agents.contains_key(&index) || agents.len() < MAX_WORKFLOW_AGENTS => {
                let parsed = WorkflowAgentEntry {
                    index,
                    label: text("label").unwrap_or_else(|| format!("agent {index}")),
                    state: entry.get("state").and_then(Value::as_str).unwrap_or_default().to_owned(),
                    phase_index: count("phaseIndex"),
                    phase_title: text("phaseTitle"),
                    agent_id: text("agentId").filter(|id| is_safe_id(id)),
                    model: text("model"),
                    attempt: count("attempt"),
                    started_at: entry.get("startedAt").and_then(Value::as_f64).filter(|n| n.is_finite()),
                    last_tool_name: text("lastToolName"),
                    last_tool_summary: text("lastToolSummary"),
                    prompt_preview: text("promptPreview"),
                    tokens: count("tokens"),
                    tool_calls: count("toolCalls"),
                    duration_ms: count("durationMs"),
                    result_preview: text("resultPreview"),
                    error: text("error"),
                    skipped: flag("skipped"),
                    blocked: flag("blocked"),
                };
                agents.insert(index, parsed);
            }
            _ => {}
        }
    }
    let mut snapshot = WorkflowProgressSnapshot { phases: phases.into_values().collect(), agents: agents.into_values().collect() };
    snapshot.phases.sort_by_key(|phase| phase.index);
    snapshot.agents.sort_by_key(|agent| agent.index);
    Some(snapshot)
}

/// A slot's state in the shared vocabulary. The CLI's states are `start | progress | done | error`: `start` is queued until the agent has a
/// `started_at`, a user's skip is an `error` marked `skipped`, and an unknown state reads as running once the agent has started.
pub fn workflow_agent_status(entry: &WorkflowAgentEntry) -> RuntimeTaskStatus {
    match entry.state.as_str() {
        "done" => RuntimeTaskStatus::Completed,
        "error" if entry.skipped == Some(true) => RuntimeTaskStatus::Cancelled,
        "error" => RuntimeTaskStatus::Failed,
        "progress" => RuntimeTaskStatus::Running,
        _ if entry.started_at.is_some() => RuntimeTaskStatus::Running,
        _ => RuntimeTaskStatus::Pending,
    }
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
    json::stringify(&(
        &entry.state,
        entry.attempt,
        &entry.agent_id,
        entry.started_at,
        entry.tokens,
        entry.tool_calls,
        &entry.last_tool_name,
        &entry.last_tool_summary,
        &entry.result_preview,
        &entry.error,
        entry.phase_index,
        &entry.label,
        &entry.model,
    ))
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
    let text = |key: &str| as_text(result?.get(key));
    Some(WorkflowLaunch {
        task_id: text("taskId")?,
        run_handles: TaskRunHandles {
            run_id: text("runId"),
            script_path: text("scriptPath"),
            transcript_dir: text("transcriptDir"),
            session_url: text("sessionUrl").filter(|url| rt::re!(r"^https?:\/\/", "i").test(url)),
            origin: rt::Origin::new(),
        },
    })
}

/// The line the CLI puts before a workflow agent's computed task, and the one that ends its preamble: the task text follows, every line
/// indented by two spaces (so a forged frame line inside it cannot sit at column zero).
const WORKFLOW_HARNESS_PREFIX: &str = "[Workflow harness";
const WORKFLOW_HARNESS_TASK_MARKER: &str = "The computed task text follows:\n";
/// The task a workflow agent was given, out of its transcript's first `user` record: the whole of it, where `prompt_preview` is a preview.
/// `None` for any other record.
pub fn workflow_agent_prompt_of(record: &Value) -> Option<String> {
    if json::get_str(record, &["type"]) != Some("user") {
        return None;
    }
    let text = match json::get_object(record, &["message"])?.get("content")? {
        Value::String(text) => text.clone(),
        Value::Array(blocks) => match blocks.as_slice() {
            [Value::Object(block)] if block.get("type").and_then(Value::as_str) == Some("text") => as_text(block.get("text"))?,
            _ => return None,
        },
        _ => return None,
    };
    if !text.starts_with(WORKFLOW_HARNESS_PREFIX) {
        return None;
    }
    let (_, task) = text.split_once(WORKFLOW_HARNESS_TASK_MARKER)?;
    Some(task.split('\n').map(|line| line.strip_prefix("  ").unwrap_or(line)).collect::<Vec<_>>().join("\n"))
}
