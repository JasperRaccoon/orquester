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
use super::workflow::{
    WorkflowAgentEntry, WorkflowProgressSnapshot, as_count, as_text, is_safe_id, parse_workflow_progress, workflow_agent_prompt_of,
    workflow_agent_status,
};
use indexmap::{IndexMap, IndexSet};
use orq_api_agent_chat_13::api_pkg::agent_chat::{RuntimeTaskStatus, TaskRunHandles, TaskWorkflowPhase};
use rt::fs::constants::{O_NOFOLLOW, O_RDONLY};
use rt::json::{self, Map, Value};
use rt::{Result, buffer, fs, path, str16};
use serde::{Deserialize, Serialize};
use serde_json::json;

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

/// Bounds on what one resume reads, so a huge fleet cannot stall the host.
const MAX_SNAPSHOT_BYTES: usize = 8 * 1024 * 1024;
const MAX_AGENT_TRANSCRIPT_BYTES: usize = 16 * 1024 * 1024;
const MAX_RUN_TRANSCRIPT_BYTES: usize = 64 * 1024 * 1024;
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

/// The launch text the model reads: `Workflow launched in background. Task ID: …\nSummary: …\nTranscript dir: …\nScript file: …\nRun ID: …`
/// (fixture 17). The transcript keeps this text; `get_session_messages` drops the structured `toolUseResult`.
fn parse_workflow_launch_text(text: &str) -> Option<WorkflowLaunchText> {
    if !text.starts_with("Workflow launched") {
        return None;
    }
    let field = |pattern: &rt::Regex| -> Option<String> {
        let value = str16::trim(pattern.exec(text)?.get(1)?);
        (!value.is_empty()).then(|| value.to_owned())
    };
    let task_id = field(rt::re!(r"(?:^|\s)Task ID:[ \t]*([^\n]+)"))?;
    let run_id = field(rt::re!(r"(?:^|\s)Run ID:[ \t]*([^\n]+)")).filter(|id| is_safe_id(id))?;
    Some(WorkflowLaunchText { task_id, run_id, summary: field(rt::re!(r"(?:^|\s)Summary:[ \t]*([^\n]+)")) })
}

fn is_contained(parent: &str, child: &str) -> bool {
    let relative = path::relative(parent, child);
    relative != ".." && !relative.starts_with("../") && !path::is_absolute(&relative)
}

async fn try_read_bounded(file: String, max_bytes: usize, session_dir: &str, projects_dir: &str) -> Result<Option<String>> {
    let paths = [projects_dir.to_owned(), session_dir.to_owned(), file];
    let real = rt::promise::all(paths.map(|path| async move { fs::realpath(&path).await })).await?;
    let [projects_root, root, target] = real.as_slice() else {
        return Ok(None);
    };
    if !is_contained(projects_root, root) || !is_contained(root, target) {
        return Ok(None);
    }
    // Read the verified target through one handle. O_NOFOLLOW rejects a final component swapped for a link between realpath and open.
    let handle = fs::open(target, O_RDONLY | O_NOFOLLOW).await?;
    let read = async {
        let stat = handle.stat().await?;
        if !stat.is_file() || stat.size > max_bytes as i64 {
            return Ok(None);
        }
        // A transcript can grow after fstat. Read at most one byte past the cap from this handle so concurrent appends cannot allocate
        // unbounded data.
        let mut bytes: Vec<u8> = Vec::new();
        while bytes.len() <= max_bytes {
            let chunk = handle.read_up_to((64 * 1024).min(max_bytes + 1 - bytes.len()), Some(bytes.len() as i64)).await?;
            if chunk.is_empty() {
                break;
            }
            bytes.extend_from_slice(&chunk);
        }
        Ok((bytes.len() <= max_bytes).then(|| buffer::into_utf8(bytes)))
    };
    let read = read.await;
    handle.close().await?;
    read
}

/// The text of `file`, or `None` when it cannot be read, is over `max_bytes`, or resolves outside the session (or that outside the projects).
async fn read_bounded(file: String, max_bytes: usize, input: &ReadWorkflowHistoryRunInput) -> Option<String> {
    try_read_bounded(file, max_bytes, &input.session_dir, &input.projects_dir).await.ok().flatten()
}

/// A torn last line from a crash is left out: the rest is still good.
fn parse_json_lines(text: &str) -> Vec<Value> {
    text.split('\n').filter(|line| !str16::trim(line).is_empty()).filter_map(|line| json::parse(line).ok()).collect()
}

/// The journal's view of a run the CLI never finished writing a snapshot for (it crashed, or its session was killed): each agent that
/// started, keyed by its cache key (a retry keeps the key and gets a new id), with its label, phase and whether it returned or failed.
fn agents_from_journal(journal: &[Value]) -> Vec<WorkflowAgentEntry> {
    let mut by_key: IndexMap<String, WorkflowAgentEntry> = IndexMap::new();
    let mut phase_index: IndexMap<String, i64> = IndexMap::new();
    for entry in journal.iter().filter_map(Value::as_object) {
        let Some(key) = as_text(entry.get("key")) else {
            continue;
        };
        // It becomes a file name, as on the live path (`parse_workflow_progress`).
        let Some(agent_id) = as_text(entry.get("agentId")).filter(|id| is_safe_id(id)) else {
            continue;
        };
        let kind = entry.get("type").and_then(Value::as_str);
        match kind {
            Some("started") => {
                let next = by_key.len() as i64 + 1;
                let previous = by_key.get(&key);
                let phase_title = as_text(entry.get("phase")).or_else(|| previous?.phase_title.clone());
                let phase = phase_title.clone().map(|title| {
                    let next = phase_index.len() as i64 + 1;
                    *phase_index.entry(title).or_insert(next)
                });
                let started = WorkflowAgentEntry {
                    index: previous.map_or(next, |previous| previous.index),
                    label: as_text(entry.get("label"))
                        .or_else(|| previous.map(|previous| previous.label.clone()))
                        .unwrap_or_else(|| format!("agent {next}")),
                    state: "progress".to_owned(),
                    started_at: Some(0.0),
                    agent_id: Some(agent_id),
                    attempt: Some(previous.and_then(|previous| previous.attempt).unwrap_or(0) + 1),
                    phase_title,
                    phase_index: phase,
                    ..Default::default()
                };
                by_key.insert(key, started);
            }
            Some("result" | "failed") => {
                let Some(known) = by_key.get_mut(&key).filter(|known| known.agent_id.as_ref() == Some(&agent_id)) else {
                    continue;
                };
                let returned = kind == Some("result");
                known.state = if returned { "done" } else { "error" }.to_owned();
                if returned && let Some(result) = entry.get("result") {
                    let text = result.as_str().map_or_else(|| json::stringify(result), str::to_owned);
                    known.result_preview = Some(str16::slice(&text, 0, 2000).into_owned());
                }
            }
            _ => {}
        }
    }
    by_key.into_values().collect()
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
    let ReadWorkflowHistoryRunInput { session_dir, launch, .. } = &input;
    let transcript_dir = path::join(&[session_dir, "subagents", "workflows", &launch.run_id]);
    let snapshot_file = path::join(&[session_dir, "workflows", &format!("{}.json", launch.run_id)]);
    let snapshot_text = read_bounded(snapshot_file, MAX_SNAPSHOT_BYTES, &input).await;
    let snapshot: Option<Map<String, Value>> = match snapshot_text.and_then(|text| json::parse(&text).ok()) {
        Some(Value::Object(snapshot)) => Some(snapshot),
        _ => None,
    };
    // The CLI writes the snapshot of one run; a resumed run reuses the id, so only a snapshot of THIS launch's task describes it.
    let snapshot = snapshot.filter(|snapshot| as_text(snapshot.get("taskId")).is_none_or(|task_id| task_id == launch.task_id));
    let field = |key: &str| snapshot.as_ref().and_then(|snapshot| snapshot.get(key));

    let progress = field("workflowProgress").and_then(|progress| parse_workflow_progress(&json!({ "workflow_progress": progress })));
    let WorkflowProgressSnapshot { mut phases, agents: mut entries } = progress.unwrap_or_default();
    if entries.is_empty() {
        let journal = read_bounded(path::join(&[&transcript_dir, "journal.jsonl"]), MAX_SNAPSHOT_BYTES, &input).await;
        entries = journal.map(|journal| agents_from_journal(&parse_json_lines(&journal))).unwrap_or_default();
        let mut titles: IndexMap<i64, String> = IndexMap::new();
        for entry in &entries {
            if let (Some(index), Some(title)) = (entry.phase_index, &entry.phase_title) {
                titles.insert(index, title.clone());
            }
        }
        phases = titles.into_iter().map(|(index, title)| TaskWorkflowPhase { index, title, origin: rt::Origin::new() }).collect();
        phases.sort_by_key(|phase| phase.index);
    }

    let status = match field("status").and_then(Value::as_str) {
        Some("completed") => WorkflowHistoryStatus::Completed,
        Some("failed") => WorkflowHistoryStatus::Failed,
        _ => WorkflowHistoryStatus::Stopped,
    };
    let mut budget = MAX_RUN_TRANSCRIPT_BYTES as i64;
    let mut agents = Vec::with_capacity(entries.len());
    for entry in entries {
        let mut records = Vec::new();
        if let Some(agent_id) = &entry.agent_id
            && budget > 0
        {
            let file = path::join(&[&transcript_dir, &format!("agent-{agent_id}.jsonl")]);
            if let Some(text) = read_bounded(file, MAX_AGENT_TRANSCRIPT_BYTES.min(budget as usize), &input).await {
                budget -= text.len() as i64;
                records = parse_json_lines(&text);
                records.retain(|record| matches!(json::get_str(record, &["type"]), Some("user" | "assistant")));
            }
        }
        let prompt = records.first().and_then(workflow_agent_prompt_of);
        let agent_status = match workflow_agent_status(&entry) {
            // Nothing runs after its run: an agent the run left open ended with it.
            RuntimeTaskStatus::Running | RuntimeTaskStatus::Pending if status == WorkflowHistoryStatus::Completed => {
                RuntimeTaskStatus::Completed
            }
            RuntimeTaskStatus::Running | RuntimeTaskStatus::Pending => RuntimeTaskStatus::Interrupted,
            settled => settled,
        };
        agents.push(WorkflowHistoryAgent {
            index: entry.index,
            label: entry.label,
            status: agent_status,
            phase_index: entry.phase_index,
            phase_title: entry.phase_title,
            model: entry.model,
            attempt: entry.attempt,
            prompt: prompt.or(entry.prompt_preview),
            result: entry.result_preview,
            error: entry.error,
            tokens: entry.tokens,
            tool_calls: entry.tool_calls,
            duration_ms: entry.duration_ms,
            records,
        });
    }

    WorkflowHistoryRun {
        r#type: WorkflowHistoryItemType::WorkflowRun,
        task_id: launch.task_id.clone(),
        tool_use_id: input.tool_use_id.clone(),
        workflow_name: as_text(field("workflowName")),
        description: as_text(field("summary")).or_else(|| launch.summary.clone()),
        script: as_text(field("script")),
        run_handles: TaskRunHandles { run_id: Some(launch.run_id.clone()), transcript_dir: Some(transcript_dir), ..Default::default() },
        status,
        phases,
        agents,
        tokens: as_count(field("totalTokens")),
        tool_calls: as_count(field("totalToolCalls")),
        duration_ms: as_count(field("durationMs")),
    }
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
    let mut calls: IndexSet<&str> = IndexSet::new();
    let mut launches = Vec::new();
    for block in messages.into_iter().filter_map(|message| message.as_object()?.get("content")?.as_array()).flatten() {
        let text = |key: &str| block.get(key).and_then(Value::as_str);
        match text("type") {
            Some("tool_use") if text("name") == Some("Workflow") => calls.extend(text("id")),
            Some("tool_result") if block.get("is_error") != Some(&Value::Bool(true)) => {
                let Some(tool_use_id) = text("tool_use_id").filter(|id| calls.contains(id)) else {
                    continue;
                };
                let output = match block.get("content") {
                    Some(Value::String(text)) => text.clone(),
                    Some(Value::Array(parts)) => parts
                        .iter()
                        .filter(|part| json::get_str(part, &["type"]) == Some("text"))
                        .filter_map(|part| part.get("text").filter(|text| !text.is_null()).map(json::string))
                        .collect(),
                    _ => String::new(),
                };
                if let Some(launch) = parse_workflow_launch_text(&output) {
                    launches.push(WorkflowLaunchCall { tool_use_id: tool_use_id.to_owned(), launch });
                }
            }
            _ => {}
        }
    }
    launches
}

#[cfg(test)]
#[path = "workflow_edges_test.rs"]
mod workflow_edges_test;
