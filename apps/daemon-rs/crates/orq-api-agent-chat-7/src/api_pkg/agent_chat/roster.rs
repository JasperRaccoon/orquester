//! Port of packages/api/src/agent-chat/roster.ts
//!
//! The subagent roster fold (spec §7.6), from T3 Code (MIT): `packages/client-runtime/src/state/subagentRuntime.ts`.
//!
//! Rules the implementation owes:
//! - the fold is keyed by `taskId` and carries the linkage bundle the task events repeat on **every** row, so it survives
//!   activity retention even if the `task.started` row aged out;
//! - metadata is **never downgraded to null** by a later partial event;
//! - a `task.completed {status: "stopped"}` folds to `interrupted`;
//! - when the session is not live, every still-**active** row becomes `interrupted`, while an `idle` row is left alone (a
//!   resumable child stays resumable);
//! - the roster is capped at [`ROSTER_LIMIT`], evicting live rows last and newest-settled
//!   first, and updates must **never reshuffle rows that remain visible**.
//!
//! Differs from T3 in one deliberate way (§7.6): T3 drops background rows, this fold keeps them and stamps
//! [`RuntimeSubagent::agent_kind`].
//!
//! Sharing in Rust: activities and roster rows are `Rc`s, and `Rc::ptr_eq` is TS's `===`. A row whose task did not change
//! comes back as the same `Rc` on every read; nobody may write one.

use indexmap::{IndexMap, IndexSet};
use orq_api_agent_chat_2::api_pkg::agent_chat::runtime_events::{TaskRunHandles, TaskWorkflowPhase};
use orq_api_agent_chat_4::api_pkg::agent_chat::thread::{
    ACTIVE_SUBAGENT_STATUSES, AgentPanelModel, AgentPanelPhaseState, AgentPanelWorkflowGroup, AgentPanelWorkflowPhase, ROSTER_LIMIT,
    RuntimeSubagent, RuntimeSubagentAgentKind, RuntimeSubagentKind, RuntimeSubagentStatus, SubagentActivityEntry, SubagentUsage,
    TERMINAL_SUBAGENT_STATUSES, ThreadActivityItem,
};
use rt::intl::locale_compare;
use rt::str16;
use serde_json::{Map, Value};
use std::cell::RefCell;
use std::rc::Rc;

const RECENT_ACTIVITY_LIMIT: usize = 6;
const SUMMARY_CHAR_LIMIT: usize = 180;

fn is_terminal(status: RuntimeSubagentStatus) -> bool {
    TERMINAL_SUBAGENT_STATUSES.contains(&status)
}

fn is_active(status: RuntimeSubagentStatus) -> bool {
    ACTIVE_SUBAGENT_STATUSES.contains(&status)
}

fn bounded(value: &str) -> String {
    if str16::len(value) <= SUMMARY_CHAR_LIMIT {
        value.to_owned()
    } else {
        format!("{}…", str16::slice(value, 0, SUMMARY_CHAR_LIMIT as i64 - 1))
    }
}

/// Appends to the ring buffer, deduping consecutive identical summaries.
fn append_activity(entries: &mut Vec<SubagentActivityEntry>, at: &str, summary: &str) {
    let summary = bounded(summary);
    if entries.last().is_some_and(|last| last.summary == summary) {
        return;
    }
    entries.push(SubagentActivityEntry { at: at.to_owned(), summary, origin: rt::Origin::new() });
    if entries.len() > RECENT_ACTIVITY_LIMIT {
        entries.drain(..entries.len() - RECENT_ACTIVITY_LIMIT);
    }
}

/// The trimmed text, `None` when there is none.
fn as_string(value: Option<&Value>) -> Option<&str> {
    value?.as_str().map(str16::trim).filter(|text| !text.is_empty())
}

/// `as_string` for a stored field.
fn as_owned(value: Option<&Value>) -> Option<String> {
    as_string(value).map(str::to_owned)
}

/// A finite number of at least 0. The roster's counts are whole (`i64`), so a fraction loses its decimals.
fn as_count(value: Option<&Value>) -> Option<i64> {
    let number = value?.as_number()?;
    if let Some(whole) = number.as_i64() {
        return (whole >= 0).then_some(whole);
    }
    number.as_f64().filter(|n| n.is_finite() && *n >= 0.0).map(|n| n as i64)
}

fn as_usage(value: Option<&Value>) -> Option<SubagentUsage> {
    let record = value?.as_object()?;
    Some(SubagentUsage {
        total_tokens: as_count(record.get("totalTokens"))?,
        input_tokens: as_count(record.get("inputTokens")),
        cached_input_tokens: as_count(record.get("cachedInputTokens")),
        output_tokens: as_count(record.get("outputTokens")),
        reasoning_output_tokens: as_count(record.get("reasoningOutputTokens")),
        tool_uses: as_count(record.get("toolUses")),
        duration_ms: as_count(record.get("durationMs")),
        origin: rt::Origin::new(),
    })
}

/// Field-wise maximum merge. Cumulative totals never shrink, duplicate or late frames are idempotent, and a terminal payload
/// carrying only `totalTokens` must not wipe a known breakdown.
fn merge_usage_max(current: Option<SubagentUsage>, incoming: Option<SubagentUsage>) -> Option<SubagentUsage> {
    let (current, incoming) = match (current, incoming) {
        (Some(current), Some(incoming)) => (current, incoming),
        (current, incoming) => return current.or(incoming),
    };
    // `None` orders below every count, so this is TS's `pick`.
    Some(SubagentUsage {
        total_tokens: current.total_tokens.max(incoming.total_tokens),
        input_tokens: current.input_tokens.max(incoming.input_tokens),
        cached_input_tokens: current.cached_input_tokens.max(incoming.cached_input_tokens),
        output_tokens: current.output_tokens.max(incoming.output_tokens),
        reasoning_output_tokens: current.reasoning_output_tokens.max(incoming.reasoning_output_tokens),
        tool_uses: current.tool_uses.max(incoming.tool_uses),
        duration_ms: current.duration_ms.max(incoming.duration_ms),
        origin: rt::Origin::new(),
    })
}

/// The kind a task type names outright, sticky for its row: a spawn batch, and the two rows that drive work rather than do it,
/// a provider's scheduled prompt (`scheduled`, a Grok `/loop`) and, read-only, an autonomous goal (`goal`). No adapter writes
/// the `goal` task type since 2026-09-27, but a 2026-09-26/27 build did, and its logs must still fold to this kind rather than
/// to a background shell.
fn kind_of_task_type(task_type: Option<&Value>) -> Option<RuntimeSubagentKind> {
    match task_type?.as_str()? {
        "subagent_batch" => Some(RuntimeSubagentKind::SubagentBatch),
        "scheduled" => Some(RuntimeSubagentKind::Loop),
        "goal" => Some(RuntimeSubagentKind::Goal),
        _ => None,
    }
}

/// A row that drives work (a loop or a goal) and is no work of its own.
pub fn is_driver_kind(kind: RuntimeSubagentKind) -> bool {
    matches!(kind, RuntimeSubagentKind::Loop | RuntimeSubagentKind::Goal)
}

fn kind_from_payload(payload: &Map<String, Value>, agent_id: &str) -> RuntimeSubagentKind {
    if let Some(named) = kind_of_task_type(payload.get("taskType")) {
        return named;
    }
    if as_string(payload.get("taskType")) == Some("local_workflow") {
        return RuntimeSubagentKind::Workflow;
    }
    if payload.contains_key("parentAgentId") || agent_id.contains(":wf:") {
        return RuntimeSubagentKind::WorkflowAgent;
    }
    RuntimeSubagentKind::Subagent
}

/// The task description, under either spelling: this design's task payloads name it `description` (§4.2), T3's name it
/// `detail`.
fn task_description(payload: &Map<String, Value>) -> Option<&str> {
    as_string(payload.get("description")).or_else(|| as_string(payload.get("detail")))
}

/// A task's agent, created by the task's FIRST `task.*` row of any of the four kinds: completion can create an agent too (its
/// start may have aged out of retention). `tool.progress` never creates one.
fn create_agent(id: &str, payload: &Map<String, Value>, at: &str) -> RuntimeSubagent {
    RuntimeSubagent {
        id: id.to_owned(),
        kind: kind_from_payload(payload, id),
        agent_kind: match payload.get("agentKind").and_then(Value::as_str) {
            Some("agent") => RuntimeSubagentAgentKind::Agent,
            _ => RuntimeSubagentAgentKind::Background,
        },
        title: as_string(payload.get("title")).or_else(|| task_description(payload)).unwrap_or(id).to_owned(),
        role: as_owned(payload.get("role")),
        model: as_owned(payload.get("model")),
        effort: as_owned(payload.get("effort")),
        status: RuntimeSubagentStatus::Pending,
        activation_count: 0,
        usage: None,
        progress: None,
        last_tool_name: None,
        result: None,
        error: None,
        output_file: None,
        exit_code: None,
        is_backgrounded: payload.get("isBackgrounded").and_then(Value::as_bool),
        left_running: None,
        parent_agent_id: as_owned(payload.get("parentAgentId")),
        agent_index: as_count(payload.get("agentIndex")),
        phase_index: as_count(payload.get("phaseIndex")),
        phase_title: as_owned(payload.get("phaseTitle")),
        attempt: as_count(payload.get("attempt")),
        workflow_name: as_owned(payload.get("workflowName")),
        phases: Vec::new(),
        run_handles: None,
        recent_activity: Vec::new(),
        first_seen_at: at.to_owned(),
        started_at: None,
        completed_at: None,
        updated_at: at.to_owned(),
        origin: rt::Origin::new(),
    }
}

/// Metadata fill from any payload: never downgrades known values to null.
fn fill_metadata(agent: &mut RuntimeSubagent, payload: &Map<String, Value>) {
    if let Some(named) = kind_of_task_type(payload.get("taskType")) {
        agent.kind = named;
    }
    // Sticky per task id: a later row with no stamp must not demote a known agent to background, but a row that names it
    // `agent` promotes one.
    if payload.get("agentKind").and_then(Value::as_str) == Some("agent") {
        agent.agent_kind = RuntimeSubagentAgentKind::Agent;
    }
    if let Some(title) = as_string(payload.get("title")) {
        agent.title = title.to_owned();
    }
    let fill = |field: &mut Option<String>, name: &str| {
        if let Some(value) = as_string(payload.get(name)) {
            *field = Some(value.to_owned());
        }
    };
    fill(&mut agent.role, "role");
    fill(&mut agent.model, "model");
    fill(&mut agent.effort, "effort");
    if let Some(parent_agent_id) = as_string(payload.get("parentAgentId")) {
        agent.parent_agent_id = Some(parent_agent_id.to_owned());
        if agent.kind == RuntimeSubagentKind::Subagent {
            agent.kind = RuntimeSubagentKind::WorkflowAgent;
        }
    }
    fill(&mut agent.workflow_name, "workflowName");
    if as_string(payload.get("taskType")) == Some("local_workflow") {
        agent.kind = RuntimeSubagentKind::Workflow;
    }
    if let Some(agent_index) = as_count(payload.get("agentIndex")) {
        agent.agent_index = Some(agent_index);
    }
    if let Some(phase_index) = as_count(payload.get("phaseIndex")) {
        agent.phase_index = Some(phase_index);
    }
    fill(&mut agent.phase_title, "phaseTitle");
    if let Some(attempt) = as_count(payload.get("attempt")) {
        // A new attempt on a workflow slot is a reactivation of the same identity: clear the previous attempt's terminal
        // detail so the status transition (terminal → running, in `apply_status`) reads as a fresh run. The activation bump
        // lives ONLY in `apply_status`: bumping here too counted every retry twice.
        if agent.attempt.is_some_and(|known| attempt > known) {
            agent.result = None;
            agent.error = None;
            agent.completed_at = None;
        }
        agent.attempt = Some(attempt);
    }
    fill(&mut agent.output_file, "outputFile");
    // Sticky upwards: a task that was moved to the background (Ctrl+B) stays background; a later row that omits the flag never
    // demotes it.
    match payload.get("isBackgrounded").and_then(Value::as_bool) {
        Some(true) => agent.is_backgrounded = Some(true),
        Some(false) if agent.is_backgrounded.is_none() => agent.is_backgrounded = Some(false),
        _ => {}
    }
    // Any integer: a shell killed by a signal reports a negative code.
    if let Some(exit_code) = payload.get("exitCode").and_then(rt::json::int) {
        agent.exit_code = Some(exit_code);
    }
    if let Some(entries) = payload.get("phases").and_then(Value::as_array) {
        let mut phases: Vec<TaskWorkflowPhase> = entries
            .iter()
            .filter_map(Value::as_object)
            .filter_map(|record| {
                let index = as_count(record.get("index"))?;
                Some(TaskWorkflowPhase { index, title: as_owned(record.get("title"))?, origin: rt::Origin::new() })
            })
            .collect();
        if !phases.is_empty() {
            phases.sort_by_key(|phase| phase.index);
            agent.phases = phases;
        }
    }
    if let Some(record) = payload.get("runHandles").and_then(Value::as_object) {
        let run_handles = TaskRunHandles {
            run_id: as_owned(record.get("runId")),
            script_path: as_owned(record.get("scriptPath")),
            transcript_dir: as_owned(record.get("transcriptDir")),
            // Defence in depth: the adapter already sanitises, but payloads are not schema-validated on the read path.
            session_url: as_owned(record.get("sessionUrl")).filter(|url| rt::re!(r"^https?:\/\/", "i").test(url)),
            origin: rt::Origin::new(),
        };
        if run_handles != TaskRunHandles::default() {
            // `{ ...known, ...handles }`: the handles the row did not have come last.
            agent.run_handles = Some(match agent.run_handles.take() {
                None => run_handles,
                Some(known) => {
                    let added = [
                        ("runId", &known.run_id, &run_handles.run_id),
                        ("scriptPath", &known.script_path, &run_handles.script_path),
                        ("transcriptDir", &known.transcript_dir, &run_handles.transcript_dir),
                        ("sessionUrl", &known.session_url, &run_handles.session_url),
                    ];
                    let added = added.iter().filter(|(_, known, now)| known.is_none() && now.is_some());
                    TaskRunHandles {
                        origin: added.fold(known.origin.clone(), |origin, (key, ..)| origin.then(key)),
                        run_id: run_handles.run_id.or(known.run_id),
                        script_path: run_handles.script_path.or(known.script_path),
                        transcript_dir: run_handles.transcript_dir.or(known.transcript_dir),
                        session_url: run_handles.session_url.or(known.session_url),
                    }
                }
            });
        }
    }
}

fn apply_status(agent: &mut RuntimeSubagent, status: RuntimeSubagentStatus, at: &str) {
    let was_terminal = is_terminal(agent.status);
    let next_is_terminal = is_terminal(status);
    if was_terminal && next_is_terminal {
        // Duplicate terminal events are idempotent: first write wins, timestamps do not slide.
        return;
    }
    if (was_terminal || agent.status == RuntimeSubagentStatus::Idle)
        && matches!(status, RuntimeSubagentStatus::Running | RuntimeSubagentStatus::Pending)
    {
        // Reactivation: same identity, new run. Clear the previous run's terminal detail so a live card never shows the prior
        // run's output.
        agent.activation_count += 1;
        agent.result = None;
        agent.error = None;
        agent.completed_at = None;
        agent.left_running = None;
        if status == RuntimeSubagentStatus::Running {
            agent.started_at = Some(at.to_owned());
        }
    }
    if status == RuntimeSubagentStatus::Running && agent.started_at.is_none() {
        agent.started_at = Some(at.to_owned());
    }
    if next_is_terminal && agent.completed_at.is_none() {
        agent.completed_at = Some(at.to_owned());
    }
    agent.status = status;
}

/// What a `task.completed` row's status folds to, `None` for any other spelling.
fn task_completed_status(status: &str) -> Option<RuntimeSubagentStatus> {
    match status {
        "completed" => Some(RuntimeSubagentStatus::Completed),
        "failed" => Some(RuntimeSubagentStatus::Failed),
        "stopped" => Some(RuntimeSubagentStatus::Interrupted),
        _ => None,
    }
}

fn as_runtime_status(value: Option<&Value>) -> Option<RuntimeSubagentStatus> {
    RuntimeSubagentStatus::from_name(value?.as_str()?)
}

/// The kinds the roster reads. Every other kind folds to nothing, and so does a row of these kinds whose payload is not a
/// record or names no task ([`roster_row_of`]).
const ROSTER_ACTIVITY_KINDS: [&str; 5] = ["task.started", "task.progress", "task.updated", "task.completed", "tool.progress"];

/// The task a row belongs to on the roster (its trimmed `taskId`) and its payload, or `None` when the roster ignores the row:
/// exactly the rows every arm of [`apply_task_row`] would skip. The trim matters: `" t1 "` and `"t1"` are one task.
fn roster_row_of(activity: &ThreadActivityItem) -> Option<(&str, &Map<String, Value>)> {
    if !ROSTER_ACTIVITY_KINDS.contains(&activity.activity_kind.as_str()) {
        return None;
    }
    let payload = activity.payload.as_object()?;
    Some((as_string(payload.get("taskId"))?, payload))
}

/// One task's fold in progress: what [`apply_task_row`] reads and writes.
#[derive(Default)]
struct TaskCursor {
    /// `None` until the task's first `task.*` row creates the agent.
    agent: Option<RuntimeSubagent>,
    /// The launching tool call of the task's LATEST run. A resumed subagent keeps its task id but is launched by a new tool
    /// call, and that is the only thing that tells a genuine resume apart from a late start row.
    ///
    /// Read off `task.started` rows ONLY. Progress rows carry stable ids (`task-progress:…`, `task-usage:…`) and are replaced
    /// in place, so in list order a progress row of the relaunched run, already naming the NEW call, sits BEFORE the killed
    /// run's terminal row; reading the call off it made the resume's start row look unchanged, and the row stayed
    /// `interrupted` for as long as the agent worked.
    last_tool_use_id: Option<String>,
    /// Whether the list holds a `task.started` of the task at all, naming a launching call or not. With none, a settled task's
    /// first start row is a launch and nothing else; with one that named no call (an agent an older host launched, the agent
    /// host's `legacyLaunchStarts`), a start row naming one only records it.
    start_seen: bool,
}

/// Fold ONE roster row into ONE task's state: the body of the roster fold. `task_id` and `payload` are [`roster_row_of`] of
/// `activity`.
///
/// Every arm reads and writes `cursor` alone, the state of the row's OWN task, and the output order is decided by which row
/// creates each agent, not by anything an arm reads. So the roster is the per-task fold of each task's rows in list order,
/// followed by the cross-task post-passes of [`roster_from_engine`], which is what lets the engine refold one task instead of
/// the list.
fn apply_task_row(cursor: &mut TaskCursor, task_id: &str, activity: &ThreadActivityItem, payload: &Map<String, Value>) {
    let at = activity.created_at.as_str();
    // A workflow slot retried: the row names a later attempt than the fold knows. Read before `fill_metadata` stores the new
    // attempt. A retry reuses the slot's task id and its launching call, so a changed `toolUseId` cannot tell it from a late
    // delivery: the attempt number does.
    let known_attempt = cursor.agent.as_ref().and_then(|agent| agent.attempt);
    let retried = matches!((known_attempt, as_count(payload.get("attempt"))), (Some(known), Some(attempt)) if attempt > known);

    match activity.activity_kind.as_str() {
        "task.started" => {
            let agent = cursor.agent.get_or_insert_with(|| create_agent(task_id, payload, at));
            fill_metadata(agent, payload);
            // Order-robustness: a start row arriving after a terminal state is a late/out-of-order delivery and only fills
            // metadata: it must not reopen the run. Guard on the status itself, not the activation count: a task first seen
            // via a terminal `task.updated` has zero activations but is still settled.
            //
            // EXCEPT a resume. Claude resumes a subagent under the SAME task id. The resume's start row names a NEW launching
            // tool call, a late delivery of the old run names the old one, so a changed `toolUseId` reopens the row as a new
            // activation and an unchanged one does not.
            //
            // And a start row naming a call when the list holds NO start of the task: the list began after the launch (a Claude
            // session imported past its compaction opens with the resumed CLI's `stopped` notice for an agent launched before
            // it), so there is no old run's start for this row to be a late delivery of.
            let resumed = is_terminal(agent.status)
                && as_string(payload.get("toolUseId")).is_some_and(|tool_use_id| match cursor.last_tool_use_id.as_deref() {
                    Some(previous) => tool_use_id != previous,
                    None => !cursor.start_seen,
                });
            if agent.activation_count == 0 && !is_terminal(agent.status) {
                agent.activation_count = 1;
                agent.started_at.get_or_insert_with(|| at.to_owned());
                agent.status = RuntimeSubagentStatus::Running;
            } else if agent.status == RuntimeSubagentStatus::Idle || resumed || (retried && is_terminal(agent.status)) {
                apply_status(agent, RuntimeSubagentStatus::Running, at);
            }
            if let Some(description) = task_description(payload)
                && agent.title == agent.id
            {
                agent.title = description.to_owned();
            }
            agent.updated_at = at.to_owned();
        }
        "task.progress" => {
            let existed = cursor.agent.is_some();
            let agent = cursor.agent.get_or_insert_with(|| create_agent(task_id, payload, at));
            fill_metadata(agent, payload);
            if agent.activation_count == 0 {
                agent.activation_count = 1;
            }
            let usage_snapshot = payload.get("usageSnapshot") == Some(&Value::Bool(true));
            if let Some(explicit_status) = as_runtime_status(payload.get("status")) {
                apply_status(agent, explicit_status, at);
            } else if (!usage_snapshot || !existed)
                && (!is_terminal(agent.status) || retried)
                && agent.status != RuntimeSubagentStatus::Idle
            {
                apply_status(agent, RuntimeSubagentStatus::Running, at);
            }
            let summary = as_string(payload.get("summary"));
            if let Some(summary) = summary {
                agent.progress = Some(bounded(summary));
                append_activity(&mut agent.recent_activity, at, summary);
            }
            if let Some(last_tool_name) = as_string(payload.get("lastToolName")) {
                agent.last_tool_name = Some(last_tool_name.to_owned());
                if summary.is_none() {
                    append_activity(&mut agent.recent_activity, at, &format!("▸ {last_tool_name}"));
                }
            }
            if let Some(error) = as_string(payload.get("error")) {
                agent.error = Some(bounded(error));
            }
            agent.usage = merge_usage_max(agent.usage.take(), incoming_usage(payload));
            agent.updated_at = at.to_owned();
        }
        "task.updated" => {
            let agent = cursor.agent.get_or_insert_with(|| create_agent(task_id, payload, at));
            fill_metadata(agent, payload);
            if let Some(description) = task_description(payload) {
                agent.progress = Some(bounded(description));
            }
            // A task first seen via `task.updated` (its start row aged out) has run at least once: zero activations would
            // misreport "run 0" and let a later start row treat it as never-started.
            if agent.activation_count == 0 {
                agent.activation_count = 1;
            }
            let was_terminal = is_terminal(agent.status);
            if let Some(status) = as_runtime_status(payload.get("status")) {
                apply_status(agent, status, at);
            }
            if let Some(error) = as_string(payload.get("error")) {
                agent.error = Some(bounded(error));
            }
            // Provider end time beats ingestion time for the transition that actually settled the run.
            if let Some(ended_at) = as_string(payload.get("endedAt"))
                && !was_terminal
                && is_terminal(agent.status)
            {
                agent.completed_at = Some(ended_at.to_owned());
            }
            agent.updated_at = at.to_owned();
        }
        "task.completed" => {
            let agent = cursor.agent.get_or_insert_with(|| create_agent(task_id, payload, at));
            fill_metadata(agent, payload);
            if agent.activation_count == 0 {
                agent.activation_count = 1;
            }
            let summary = as_string(payload.get("summary")).or_else(|| task_description(payload));
            let incoming_usage = incoming_usage(payload);
            // The end of a later attempt whose start and progress never reached this fold: it is that attempt's outcome, not a
            // duplicate of the last.
            if retried && is_terminal(agent.status) {
                apply_status(agent, RuntimeSubagentStatus::Running, at);
            }
            // Already terminal: status and timestamps are frozen (first write wins) but the completion still ENRICHES. Claude
            // commonly emits a terminal `task.updated` before `task.completed`, and the completion carries the result summary
            // and final usage the update lacked.
            if is_terminal(agent.status) {
                if let Some(summary) = summary {
                    let field = if agent.status == RuntimeSubagentStatus::Failed { &mut agent.error } else { &mut agent.result };
                    field.get_or_insert_with(|| bounded(summary));
                }
                agent.usage = merge_usage_max(agent.usage.take(), incoming_usage);
                return;
            }
            let status = as_string(payload.get("status")).and_then(task_completed_status).unwrap_or(RuntimeSubagentStatus::Completed);
            apply_status(agent, status, at);
            if let Some(summary) = summary {
                if status == RuntimeSubagentStatus::Failed {
                    agent.error.get_or_insert_with(|| bounded(summary));
                } else {
                    agent.result = Some(bounded(summary));
                }
            }
            if payload.get("leftRunning") == Some(&Value::Bool(true)) && status == RuntimeSubagentStatus::Interrupted {
                agent.left_running = Some(true);
            }
            agent.usage = merge_usage_max(agent.usage.take(), incoming_usage);
            agent.updated_at = at.to_owned();
        }
        "tool.progress" => {
            // Agent-owned heartbeat: "what it's doing right now". It never creates the agent: a heartbeat before the task's
            // first `task.*` row is inert.
            let Some(agent) = cursor.agent.as_mut() else { return };
            if let Some(tool_name) = as_string(payload.get("toolName")) {
                agent.last_tool_name = Some(tool_name.to_owned());
                append_activity(&mut agent.recent_activity, at, &format!("▸ {tool_name}"));
            }
            agent.updated_at = at.to_owned();
        }
        _ => {}
    }

    if activity.activity_kind == "task.started" {
        if let Some(tool_use_id) = as_string(payload.get("toolUseId")) {
            cursor.last_tool_use_id = Some(tool_use_id.to_owned());
        }
        cursor.start_seen = true;
    }
}

fn incoming_usage(payload: &Map<String, Value>) -> Option<SubagentUsage> {
    as_usage(payload.get("usage")).or_else(|| as_usage(payload.get("typedUsage")))
}

/// What a roster read is told about the thread, for [`fold_subagent_activities`] and [`roster_from_engine`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RosterOptions {
    /// `Some(false)` derives interruption: background tasks die with their provider session. `None` reads as live.
    pub session_live: Option<bool>,
}

/// Fold the thread's `task.*` activities into roster rows. Tolerant by construction: malformed rows are skipped one by one,
/// unknown kinds are ignored. Pure. It is a fresh [`RosterEngine`] read once, so the engine's invariant holds by
/// construction for a fresh engine.
///
/// `session_live: Some(false)` derives interruption: agents whose terminal rows were lost (host restart, crash) must not read
/// as running forever. `idle` is preserved.
pub fn fold_subagent_activities(activities: &[Rc<ThreadActivityItem>], options: RosterOptions) -> Vec<Rc<RuntimeSubagent>> {
    roster_from_engine(&create_roster_engine(activities), options)
}

// --- The incremental roster (design `2026-09-23-fold-performance-design.md` §A3) ---

/// The incremental form of [`fold_subagent_activities`]: what the thread fold keeps between events so a task row costs that
/// task's rows, not the whole activity list. **Opaque** and **immutable**, used as `Rc<RosterEngine>`: no operation mutates
/// its input engine or any row. Each returns a new engine, or the same `Rc` when the change is nothing the roster reads.
///
/// The invariant every operation keeps: for the activity list L an engine stands for (the list it was created from, with
/// every append applied at the end and every replacement applied in place), `roster_from_engine(engine, options)` equals
/// `fold_subagent_activities(L, options)`.
#[derive(Debug)]
pub struct RosterEngine {
    /// Every task that has an agent, by creation ordinal: the roster's order before the cap. Never needs re-sorting: an
    /// append creates its agent last, and a replacement keeps the row's kind and task.
    created: Vec<Rc<TaskFold>>,
    /// Task id → ordinal for every created task. Copied only when an agent is created.
    ordinals: Rc<IndexMap<String, usize>>,
    /// Tasks with rows but no agent yet: only `tool.progress` rows so far.
    uncreated: Rc<IndexMap<String, Rc<TaskFold>>>,
    /// The last cap ranking of this lineage (every engine grown from one [`create_roster_engine`] call shares it). It only
    /// speeds the next sort up; it never changes a result.
    cap_ranking: Rc<RefCell<Vec<usize>>>,
}

/// One task's share of the list an engine stands for: its roster rows and their fold. Never mutated once an engine holds it,
/// because every engine derived from the one that made it shares it.
#[derive(Debug)]
struct TaskFold {
    task_id: String,
    /// Every roster row of this task, in list order, by identity.
    rows: Vec<Rc<ThreadActivityItem>>,
    /// The fold of `rows`; `None` while only `tool.progress` rows are known.
    agent: Option<Rc<RuntimeSubagent>>,
    /// The launching tool call of the task's latest run, read off `task.started` rows only.
    last_tool_use_id: Option<String>,
    /// Whether the list holds a `task.started` of the task at all, naming a launching call or not.
    start_seen: bool,
    /// The last roster row the post-passes produced for `agent`, reused while they give the same result.
    moved_row: RefCell<Option<Rc<RuntimeSubagent>>>,
}

impl TaskFold {
    fn seal(task_id: &str, rows: Vec<Rc<ThreadActivityItem>>, cursor: TaskCursor) -> Rc<TaskFold> {
        Rc::new(TaskFold {
            task_id: task_id.to_owned(),
            rows,
            agent: cursor.agent.map(Rc::new),
            last_tool_use_id: cursor.last_tool_use_id,
            start_seen: cursor.start_seen,
            moved_row: RefCell::new(None),
        })
    }
}

impl RosterEngine {
    /// The task's current fold and, once it has an agent, its creation ordinal.
    fn task_fold(&self, task_id: &str) -> Option<(&Rc<TaskFold>, Option<usize>)> {
        match self.ordinals.get(task_id) {
            Some(&ordinal) => Some((self.created.get(ordinal)?, Some(ordinal))),
            None => Some((self.uncreated.get(task_id)?, None)),
        }
    }

    /// This engine with the task's current fold, if any, replaced by `task`. `ordinal` is the current fold's. Shares everything
    /// else.
    fn with_task_fold(&self, ordinal: Option<usize>, task: Rc<TaskFold>) -> Rc<RosterEngine> {
        let mut created = self.created.clone();
        let mut ordinals = self.ordinals.clone();
        let mut uncreated = self.uncreated.clone();
        if let Some(ordinal) = ordinal {
            if let Some(slot) = created.get_mut(ordinal) {
                *slot = task;
            }
        } else if task.agent.is_none() {
            Rc::make_mut(&mut uncreated).insert(task.task_id.clone(), task);
        } else {
            // A new agent. Only an append gets here, so its creating row is the newest row of the list and the agent goes last.
            Rc::make_mut(&mut ordinals).insert(task.task_id.clone(), created.len());
            if uncreated.contains_key(&task.task_id) {
                Rc::make_mut(&mut uncreated).shift_remove(&task.task_id);
            }
            created.push(task);
        }
        Rc::new(RosterEngine { created, ordinals, uncreated, cap_ranking: self.cap_ranking.clone() })
    }
}

/// An engine standing for `activities` (it keeps the rows, not the list).
pub fn create_roster_engine(activities: &[Rc<ThreadActivityItem>]) -> Rc<RosterEngine> {
    // While building, a task's fold is written in place: nothing can have seen it yet.
    type Build<'a> = (&'a str, Vec<Rc<ThreadActivityItem>>, TaskCursor);
    let mut created: Vec<Build> = Vec::new();
    let mut ordinals: IndexMap<String, usize> = IndexMap::new();
    let mut uncreated: IndexMap<&str, Build> = IndexMap::new();
    for activity in activities {
        let Some((task_id, payload)) = roster_row_of(activity) else { continue };
        if let Some((_, rows, cursor)) = ordinals.get(task_id).and_then(|&ordinal| created.get_mut(ordinal)) {
            rows.push(activity.clone());
            apply_task_row(cursor, task_id, activity, payload);
            continue;
        }
        let mut task = uncreated.shift_remove(task_id).unwrap_or_else(|| (task_id, Vec::new(), TaskCursor::default()));
        task.1.push(activity.clone());
        apply_task_row(&mut task.2, task_id, activity, payload);
        if task.2.agent.is_some() {
            ordinals.insert(task_id.to_owned(), created.len());
            created.push(task);
        } else {
            uncreated.insert(task_id, task);
        }
    }
    let seal = |(task_id, rows, cursor): Build| TaskFold::seal(task_id, rows, cursor);
    Rc::new(RosterEngine {
        created: created.into_iter().map(seal).collect(),
        ordinals: Rc::new(ordinals),
        uncreated: Rc::new(uncreated.into_iter().map(|(task_id, task)| (task_id.to_owned(), seal(task))).collect()),
        cap_ranking: Rc::default(),
    })
}

/// `activity` was appended at the END of the list the engine stands for. The same `Rc` when the roster never reads the row.
pub fn roster_engine_append(engine: &Rc<RosterEngine>, activity: &Rc<ThreadActivityItem>) -> Rc<RosterEngine> {
    let Some((task_id, payload)) = roster_row_of(activity) else {
        return engine.clone();
    };
    let known = engine.task_fold(task_id);
    let (mut rows, mut cursor) = match known {
        Some((task, _)) => {
            let mut rows = Vec::with_capacity(task.rows.len() + 1);
            rows.extend_from_slice(&task.rows);
            // Copy-on-write: the stored agent is shared with `engine` and possibly on screen.
            let cursor = TaskCursor {
                agent: task.agent.as_deref().cloned(),
                last_tool_use_id: task.last_tool_use_id.clone(),
                start_seen: task.start_seen,
            };
            (rows, cursor)
        }
        None => (Vec::new(), TaskCursor::default()),
    };
    apply_task_row(&mut cursor, task_id, activity, payload);
    rows.push(activity.clone());
    engine.with_task_fold(known.and_then(|(_, ordinal)| ordinal), TaskFold::seal(task_id, rows, cursor))
}

/// `previous` (a row of the engine's list, by identity) was replaced IN PLACE by `next`: same list position. `None` when the
/// engine cannot apply that change incrementally; the caller then rebuilds with [`create_roster_engine`] over its current
/// list.
///
/// Applied only when both rows are roster rows of the SAME kind and the SAME task, so the same row still creates the agent and
/// the creation order stands. `None` for a change of roster relevance, of task or of kind, and for a `previous` the engine
/// does not hold, or holds twice. A change between two rows the roster ignores is no change at all: the same `Rc`.
pub fn roster_engine_replace(
    engine: &Rc<RosterEngine>,
    previous: &Rc<ThreadActivityItem>,
    next: &Rc<ThreadActivityItem>,
) -> Option<Rc<RosterEngine>> {
    let task_id = match (roster_row_of(previous), roster_row_of(next)) {
        (None, None) => return Some(engine.clone()),
        (Some((task_id, _)), Some((next_task_id, _))) if task_id == next_task_id && next.activity_kind == previous.activity_kind => task_id,
        _ => return None,
    };
    let (task, ordinal) = engine.task_fold(task_id)?;
    let mut held = task.rows.iter().enumerate().filter(|(_, row)| Rc::ptr_eq(row, previous)).map(|(at, _)| at);
    let at = held.next()?;
    if held.next().is_some() {
        return None;
    }
    if Rc::ptr_eq(next, previous) {
        return Some(engine.clone());
    }
    let mut rows = task.rows.clone();
    *rows.get_mut(at)? = next.clone();
    let cursor = fold_task_rows(task_id, &rows);
    // Guaranteed by the same-kind rule above; checked rather than assumed, because a wrong ordinal would reorder the roster
    // silently.
    if cursor.agent.is_none() != task.agent.is_none() {
        return None;
    }
    Some(engine.with_task_fold(ordinal, TaskFold::seal(task_id, rows, cursor)))
}

/// A task's fold from scratch: its rows, in list order, through [`apply_task_row`].
fn fold_task_rows(task_id: &str, rows: &[Rc<ThreadActivityItem>]) -> TaskCursor {
    let mut cursor = TaskCursor::default();
    for row in rows {
        if let Some(payload) = row.payload.as_object() {
            apply_task_row(&mut cursor, task_id, row, payload);
        }
    }
    cursor
}

/// The roster the engine's list folds to: `fold_subagent_activities(list, options)`.
///
/// O(tasks): only the cross-task post-passes run here (the workflow cascade, session-death interruption, the
/// [`ROSTER_LIMIT`] cap), on copies of the three fields they may move (`status`, `completed_at`,
/// `updated_at`). A row they leave alone IS its task's fold, the same `Rc` on every read; a row they move is reused while the
/// same fold gets the same result.
pub fn roster_from_engine(engine: &RosterEngine, options: RosterOptions) -> Vec<Rc<RuntimeSubagent>> {
    let mut rows: Vec<Working> = engine
        .created
        .iter()
        .filter_map(|task| {
            let agent = task.agent.as_ref()?;
            Some(Working {
                task,
                agent,
                status: agent.status,
                completed_at: agent.completed_at.as_deref(),
                updated_at: &agent.updated_at,
            })
        })
        .collect();

    // Consistency pass: when a workflow coordinator has settled, members that never received their own terminal row cannot still
    // be in flight: the run is over. Cascade the coordinator's outcome so stalled member rows do not read as working forever.
    //
    // Order-sensitive: coordinators are visited in roster order and read the values an earlier cascade gave them, so a nested
    // coordinator settled by its parent cascades onward only when it comes after that parent.
    let mut members_of: Option<IndexMap<&str, Vec<usize>>> = None;
    for w in 0..rows.len() {
        let Working { agent: workflow, status, completed_at, updated_at, .. } = rows[w];
        if workflow.kind != RuntimeSubagentKind::Workflow || !is_terminal(status) {
            continue;
        }
        let members_of = members_of.get_or_insert_with(|| members_by_parent(&rows));
        let Some(members) = members_of.get(workflow.id.as_str()) else { continue };
        for &m in members {
            let member = &mut rows[m];
            if is_terminal(member.status) || member.status == RuntimeSubagentStatus::Idle {
                continue;
            }
            member.status =
                if status == RuntimeSubagentStatus::Completed { status } else { RuntimeSubagentStatus::Interrupted };
            member.completed_at = member.completed_at.or(completed_at).or(Some(updated_at));
            member.updated_at = updated_at;
        }
    }

    // Session death orphans every live agent: no process remains to finish them. Mirrors the host's liveness registry clearing on
    // `session.exited`, so the roster and the tab strip can never disagree.
    if options.session_live == Some(false) {
        for row in &mut rows {
            if is_active(row.status) {
                row.status = RuntimeSubagentStatus::Interrupted;
                row.completed_at = row.completed_at.or(Some(row.updated_at));
            }
        }
    }

    // The rank decides WHICH rows survive; the original insertion order decides the order they come back in, so rows that stay
    // visible are never reshuffled (§7.6).
    if rows.len() > ROSTER_LIMIT {
        let mut keep = vec![false; rows.len()];
        for i in cap_ranking(&engine.cap_ranking, &rows).into_iter().take(ROSTER_LIMIT) {
            keep[i] = true;
        }
        let mut kept = keep.into_iter();
        rows.retain(|_| kept.next().unwrap_or(false));
    }
    rows.iter().map(roster_row).collect()
}

/// A task's fold with the post-passes' values of the three fields they move.
#[derive(Clone, Copy)]
struct Working<'a> {
    task: &'a TaskFold,
    agent: &'a Rc<RuntimeSubagent>,
    status: RuntimeSubagentStatus,
    completed_at: Option<&'a str>,
    updated_at: &'a str,
}

/// Every roster index, best first (live, then idle, then settled, each newest `updated_at` first), of which the cap keeps the
/// first [`ROSTER_LIMIT`]. A live background row is never evicted ahead of a settled agent row (§7.6).
///
/// The comparator is a STRICT total order: rank, then `updated_at` newest first, then roster index. So the ranking is the one
/// sequence the sort reaches from any starting order, which is what lets it start from the lineage's previous ranking: that one
/// is in order but for the agent the step moved, and the sort is adaptive to runs. Which ranking it holds, from which branch,
/// cannot change the result.
fn cap_ranking(last: &RefCell<Vec<usize>>, rows: &[Working]) -> Vec<usize> {
    let count = rows.len();
    let rank = |i: usize| match rows[i].status {
        status if is_active(status) => 0,
        RuntimeSubagentStatus::Idle => 1,
        _ => 2,
    };
    let mut ranked: Vec<usize> = Vec::with_capacity(count);
    let mut placed = vec![false; count];
    for &i in last.borrow().iter() {
        if i < count && !placed[i] {
            placed[i] = true;
            ranked.push(i);
        }
    }
    ranked.extend((0..count).filter(|&i| !placed[i]));
    rt::sort::sort_by(&mut ranked, |&a, &b| {
        rank(a).cmp(&rank(b)).then_with(|| locale_compare(rows[b].updated_at, rows[a].updated_at)).then(a.cmp(&b))
    });
    last.borrow_mut().clone_from(&ranked);
    ranked
}

/// Each agent's roster index, grouped by the `parent_agent_id` it names, in roster order.
fn members_by_parent<'a>(rows: &[Working<'a>]) -> IndexMap<&'a str, Vec<usize>> {
    let mut members: IndexMap<&str, Vec<usize>> = IndexMap::new();
    for (i, row) in rows.iter().enumerate() {
        if let Some(parent) = row.agent.parent_agent_id.as_deref() {
            members.entry(parent).or_default().push(i);
        }
    }
    members
}

/// The roster row of a fold the post-passes may have moved.
fn roster_row(row: &Working) -> Rc<RuntimeSubagent> {
    let same = |agent: &RuntimeSubagent| {
        row.status == agent.status && row.completed_at == agent.completed_at.as_deref() && row.updated_at == agent.updated_at
    };
    if same(row.agent) {
        return row.agent.clone();
    }
    let mut moved_row = row.task.moved_row.borrow_mut();
    if let Some(previous) = moved_row.as_ref().filter(|previous| same(previous)) {
        return previous.clone();
    }
    let moved = Rc::new(RuntimeSubagent {
        status: row.status,
        completed_at: row.completed_at.map(str::to_owned),
        updated_at: row.updated_at.to_owned(),
        ..RuntimeSubagent::clone(row.agent)
    });
    *moved_row = Some(moved.clone());
    moved
}

/// The empty panel model, returned when a thread has no agents.
pub fn empty_agent_panel_model() -> AgentPanelModel {
    AgentPanelModel::default()
}

/// Group roster rows into the view model the panel and the spawn row read.
pub fn derive_agent_panel_model(agents: &[Rc<RuntimeSubagent>]) -> AgentPanelModel {
    if agents.is_empty() {
        return empty_agent_panel_model();
    }

    let mut workflows: Vec<Rc<RuntimeSubagent>> =
        agents.iter().filter(|agent| agent.kind == RuntimeSubagentKind::Workflow).cloned().collect();
    sort_first_seen(&mut workflows);
    let workflow_ids: IndexSet<&str> = workflows.iter().map(|workflow| workflow.id.as_str()).collect();
    let mut members: IndexMap<&str, Vec<Rc<RuntimeSubagent>>> = IndexMap::new();
    let mut direct_agents: Vec<Rc<RuntimeSubagent>> = Vec::new();
    for agent in agents {
        if agent.kind == RuntimeSubagentKind::Workflow {
            continue;
        }
        match agent.parent_agent_id.as_deref().filter(|parent| workflow_ids.contains(parent)) {
            Some(parent) => members.entry(parent).or_default().push(agent.clone()),
            // Orphaned members (their coordinator aged out) fall back to the direct list.
            None => direct_agents.push(agent.clone()),
        }
    }

    let workflow_groups = workflows
        .iter()
        .map(|workflow| workflow_group(workflow, members.get(workflow.id.as_str()).map_or(&[], Vec::as_slice)))
        .collect();

    let (mut running_count, mut waiting_count, mut idle_count, mut settled_count, mut total_tokens) = (0, 0, 0, 0, 0_i64);
    for agent in agents {
        // A workflow coordinator with members is a container for those members, not work of its own: it reports running for the
        // whole run and aggregates their usage upstream in some providers. Counting it would report one more agent working than
        // there are, and double-count tokens.
        if agent.kind == RuntimeSubagentKind::Workflow && members.contains_key(agent.id.as_str()) {
            continue;
        }
        // A loop or a goal drives work and is none of its own: its fires, turns and agents are counted on their own rows, and a
        // goal's token count is everything they spent, so summing it with theirs would count it twice.
        if is_driver_kind(agent.kind) {
            continue;
        }
        match agent.status {
            RuntimeSubagentStatus::Running | RuntimeSubagentStatus::Pending => running_count += 1,
            RuntimeSubagentStatus::Waiting => waiting_count += 1,
            RuntimeSubagentStatus::Idle => idle_count += 1,
            _ => settled_count += 1,
        }
        total_tokens = total_tokens.saturating_add(agent.usage.as_ref().map_or(0, |usage| usage.total_tokens));
    }

    // Updates and the >100-agent retention ranking must never reshuffle rows that remain visible, so the display order is
    // first-seen, never status.
    sort_first_seen(&mut direct_agents);
    AgentPanelModel {
        workflows: workflow_groups,
        direct_agents,
        running_count,
        waiting_count,
        idle_count,
        settled_count,
        total_tokens,
        has_agents: true,
        live_count: running_count + waiting_count,
    }
}

fn sort_first_seen(agents: &mut Vec<Rc<RuntimeSubagent>>) {
    rt::sort::sort_by(agents, |a, b| locale_compare(&a.first_seen_at, &b.first_seen_at).then_with(|| locale_compare(&a.id, &b.id)));
}

fn workflow_group(workflow: &Rc<RuntimeSubagent>, workflow_members: &[Rc<RuntimeSubagent>]) -> AgentPanelWorkflowGroup {
    let known_phases: Vec<TaskWorkflowPhase> = if !workflow.phases.is_empty() {
        workflow.phases.clone()
    } else {
        let mut derived: IndexMap<i64, Option<&str>> = IndexMap::new();
        for member in workflow_members {
            if let Some(phase_index) = member.phase_index {
                let title = derived.entry(phase_index).or_default();
                *title = title.or(member.phase_title.as_deref());
            }
        }
        // Index-base-agnostic: Claude numbers phases from 1, synthetic and older payloads from 0. A title the provider never sent
        // is numbered from 1 either way.
        let offset = i64::from(derived.contains_key(&0));
        let mut phases: Vec<TaskWorkflowPhase> = derived
            .into_iter()
            .map(|(index, title)| TaskWorkflowPhase {
                index,
                title: title.map_or_else(|| format!("Phase {}", index.saturating_add(offset)), str::to_owned),
                origin: rt::Origin::new(),
            })
            .collect();
        phases.sort_by_key(|phase| phase.index);
        phases
    };

    let members_where = |wanted: &dyn Fn(Option<i64>) -> bool| -> Vec<Rc<RuntimeSubagent>> {
        let mut found: Vec<_> = workflow_members.iter().filter(|member| wanted(member.phase_index)).cloned().collect();
        found.sort_by_key(|member| member.agent_index.unwrap_or(0));
        found
    };
    // Unknown phase indices land here too: a member must never vanish just because its phase row was lost.
    let unphased_members = members_where(&|phase| phase.is_none_or(|index| !known_phases.iter().any(|known| known.index == index)));
    let phases = known_phases
        .iter()
        .map(|phase| {
            let members = members_where(&|index| index == Some(phase.index));
            // Idle members count as active for phase liveness: a resumable child has not finished the phase.
            let active_count =
                members.iter().filter(|member| is_active(member.status) || member.status == RuntimeSubagentStatus::Idle).count();
            let settled_count = members.iter().filter(|member| is_terminal(member.status)).count();
            let state = if members.is_empty() {
                AgentPanelPhaseState::Pending
            } else if active_count > 0 {
                AgentPanelPhaseState::Running
            } else if settled_count == members.len() {
                AgentPanelPhaseState::Done
            } else {
                AgentPanelPhaseState::Pending
            };
            AgentPanelWorkflowPhase {
                index: phase.index,
                title: phase.title.clone(),
                members,
                state,
                active_count: active_count as i64,
                settled_count: settled_count as i64,
            }
        })
        .collect();
    AgentPanelWorkflowGroup { workflow: workflow.clone(), phases, unphased_members }
}

/// Why `/task/stop` cannot stop the roster row `task_id` names, or `None` when it can. One rule for both sides: the host
/// refuses the command with this message, and the client offers a row's Stop only where it answers `None`. The provider's own
/// capability (`supportsTaskStop`) is the caller's to check.
///
/// Refused: a row the roster does not list, a row no longer at work, a loop or a goal, and a workflow's member: a row whose
/// parent is a workflow row, or a Claude member's synthetic `<workflowTaskId>:wf:<index>` id even with its coordinator
/// evicted. A provider runs a workflow as ONE task, so the run can be stopped, never one of its agents.
pub fn task_stop_refusal(roster: &[Rc<RuntimeSubagent>], task_id: &str) -> Option<&'static str> {
    let Some(task) = roster.iter().find(|agent| agent.id == task_id) else {
        return Some("This thread lists no such task.");
    };
    let parent = task.parent_agent_id.as_ref().and_then(|parent| roster.iter().find(|agent| agent.id == *parent));
    if task.id.contains(":wf:") || parent.is_some_and(|parent| parent.kind == RuntimeSubagentKind::Workflow) {
        return Some("A workflow's agents cannot be stopped one by one. Stop the whole workflow instead.");
    }
    if is_driver_kind(task.kind) {
        return Some("A loop or a goal is not a task of its own. Use Stop to end it.");
    }
    if !is_active(task.status) {
        return Some("This task is no longer running.");
    }
    None
}

#[cfg(test)]
#[path = "roster_test.rs"]
mod roster_test;
