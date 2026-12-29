//! Port of packages/api/src/agent-chat/roster.test.ts, with the builders it takes from `test-helpers.ts`.
//!
//! Parity cases from T3 Code (MIT): `packages/client-runtime/src/state/subagentRuntime.test.ts`, adjusted for the one deliberate
//! difference: this design LISTS background rows instead of dropping them.
use super::*;
use orq_api_agent_chat_4::api_pkg::agent_chat::thread::ThreadActivityTone;
use serde_json::json;
use std::cell::Cell;

type Status = RuntimeSubagentStatus;
type Row = Rc<ThreadActivityItem>;

thread_local!(static ACTIVITY_COUNTER: Cell<i64> = const { Cell::new(0) });

fn reset_activity_ids() {
    ACTIVITY_COUNTER.set(0);
}

/// Build one activity item, stamped one second after the previous one.
fn activity(activity_kind: &str, payload: Value) -> Row {
    let n = ACTIVITY_COUNTER.get() + 1;
    ACTIVITY_COUNTER.set(n);
    let at = rt::date::iso(rt::date::utc(2026, 0, 1, 0, 0, 0, 0) + n * 1000);
    Rc::new(ThreadActivityItem::new(format!("a{n}"), ThreadActivityTone::Info, activity_kind, payload, at))
}

fn activity_with_id(activity_kind: &str, payload: Value, id: &str) -> Row {
    Rc::new(ThreadActivityItem { id: id.into(), ..ThreadActivityItem::clone(&activity(activity_kind, payload)) })
}

fn merged(mut base: Value, extra: Value) -> Value {
    base.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
    base
}

/// An agent-stamped task payload: the roster's normal input.
fn agent_task(task_id: &str, extra: Value) -> Value {
    merged(json!({ "taskId": task_id, "agentKind": "agent" }), extra)
}

fn fold(rows: &[Row]) -> Vec<Rc<RuntimeSubagent>> {
    fold_subagent_activities(rows, RosterOptions::default())
}

#[track_caller]
fn by_id<'a>(agents: &'a [Rc<RuntimeSubagent>], id: &str) -> &'a RuntimeSubagent {
    agents.iter().find(|entry| entry.id == id).unwrap_or_else(|| panic!("no roster row for {id}"))
}

fn ids(agents: &[Rc<RuntimeSubagent>]) -> Vec<&str> {
    agents.iter().map(|agent| agent.id.as_str()).collect()
}

fn total_tokens(agent: &RuntimeSubagent) -> Option<i64> {
    agent.usage.as_ref().map(|usage| usage.total_tokens)
}

/// builds an agent from start → progress → completion
#[test]
fn builds_an_agent_from_start_progress_completion() {
    reset_activity_ids();
    let agents = fold(&[
        activity("task.started", agent_task("t1", json!({ "title": "Reviewer", "model": "opus" }))),
        activity("task.progress", agent_task("t1", json!({ "summary": "reading files", "lastToolName": "Read" }))),
        activity("task.completed", agent_task("t1", json!({ "status": "completed", "summary": "done", "usage": { "totalTokens": 120 } }))),
    ]);
    let agent = by_id(&agents, "t1");
    assert_eq!(agent.title, "Reviewer");
    assert_eq!(agent.model.as_deref(), Some("opus"));
    assert_eq!(agent.status, Status::Completed);
    assert_eq!(agent.activation_count, 1);
    assert_eq!(agent.result.as_deref(), Some("done"));
    assert_eq!(agent.last_tool_name.as_deref(), Some("Read"));
    assert_eq!(total_tokens(agent), Some(120));
    assert!(agent.started_at.is_some());
    assert!(agent.completed_at.is_some());
}

/// a task.completed {status: stopped} folds to interrupted
#[test]
fn a_stopped_completion_folds_to_interrupted() {
    reset_activity_ids();
    let agents = fold(&[
        activity("task.started", agent_task("t1", json!({}))),
        activity("task.completed", agent_task("t1", json!({ "status": "stopped" }))),
    ]);
    assert_eq!(by_id(&agents, "t1").status, Status::Interrupted);
}

/// a status that resolves through the prototype chain is not a status
#[test]
fn a_prototype_name_is_not_a_status() {
    reset_activity_ids();
    let agents = fold(&[
        activity("task.started", agent_task("t1", json!({}))),
        activity("task.completed", agent_task("t1", json!({ "status": "toString" }))),
    ]);
    assert_eq!(by_id(&agents, "t1").status, Status::Completed);
}

/// progress can create an agent when its start row aged out of retention
#[test]
fn progress_can_create_an_agent() {
    reset_activity_ids();
    let agents = fold(&[activity("task.progress", agent_task("t1", json!({ "summary": "still working" })))]);
    let agent = by_id(&agents, "t1");
    assert_eq!(agent.status, Status::Running);
    assert_eq!(agent.activation_count, 1);
}

/// completion before start stays terminal; a late start only fills metadata
#[test]
fn completion_before_start_stays_terminal() {
    reset_activity_ids();
    let agents = fold(&[
        activity("task.completed", agent_task("t1", json!({ "status": "failed", "summary": "boom" }))),
        activity("task.started", agent_task("t1", json!({ "title": "Late title" }))),
    ]);
    let agent = by_id(&agents, "t1");
    assert_eq!(agent.status, Status::Failed);
    assert_eq!(agent.title, "Late title");
    assert_eq!(agent.error.as_deref(), Some("boom"));
}

/// a start row with a NEW launching call after a terminal state is a resume and reopens the run
#[test]
fn a_start_with_a_new_launching_call_reopens_the_run() {
    reset_activity_ids();
    let cut = || {
        vec![
            activity("task.started", agent_task("t1", json!({ "title": "Audit", "toolUseId": "toolu_1" }))),
            activity("task.completed", agent_task("t1", json!({ "status": "failed", "summary": "rate limited", "toolUseId": "toolu_1" }))),
            // The resume: same task id, a new tool call, registered in the background.
            activity("task.started", agent_task("t1", json!({ "title": "Audit", "toolUseId": "toolu_2", "isBackgrounded": true }))),
        ]
    };
    let mut rows = cut();
    rows.push(activity(
        "task.progress",
        agent_task("t1", json!({ "description": "Reading", "summary": "Reading the file", "toolUseId": "toolu_2" })),
    ));
    let agents = fold(&rows);
    let agent = by_id(&agents, "t1");
    assert_eq!(agent.status, Status::Running, "the resumed run is live again");
    assert_eq!(agent.activation_count, 2, "a resume is a second activation");
    assert_eq!(agent.error, None, "the old run's failure does not label the new run");
    assert_eq!(agent.completed_at, None);
    assert_eq!(agent.progress.as_deref(), Some("Reading the file"));

    let mut rows = cut();
    rows.push(activity("task.completed", agent_task("t1", json!({ "status": "completed", "summary": "Done.", "toolUseId": "toolu_2" }))));
    let settled = fold(&rows);
    let done = by_id(&settled, "t1");
    assert_eq!(done.status, Status::Completed, "the resumed run's completion is not a duplicate terminal write");
    assert_eq!(done.result.as_deref(), Some("Done."));
    assert_eq!(done.error, None);
}

/// a shell's exit code folds as any integer
#[test]
fn a_shells_exit_code_folds_as_any_integer() {
    reset_activity_ids();
    let agents = fold(&[
        activity("task.started", json!({ "taskId": "s1", "agentKind": "background", "taskType": "local_bash", "isBackgrounded": true })),
        activity("task.completed", json!({ "taskId": "s1", "agentKind": "background", "status": "failed", "exitCode": -9 })),
    ]);
    let shell = by_id(&agents, "s1");
    assert_eq!(shell.exit_code, Some(-9));
    assert_eq!(shell.is_backgrounded, Some(true));
}

/// duplicate terminal events are idempotent: timestamps do not slide
#[test]
fn duplicate_terminal_events_are_idempotent() {
    reset_activity_ids();
    let started = activity("task.started", agent_task("t1", json!({})));
    let first = activity("task.completed", agent_task("t1", json!({ "status": "completed", "summary": "first" })));
    let agents = fold(&[
        started,
        first.clone(),
        activity("task.completed", agent_task("t1", json!({ "status": "failed", "summary": "second" }))),
    ]);
    let agent = by_id(&agents, "t1");
    assert_eq!(agent.status, Status::Completed);
    assert_eq!(agent.result.as_deref(), Some("first"), "duplicate completions keep the FIRST result");
    assert_eq!(agent.completed_at.as_ref(), Some(&first.created_at));
}

/// a long result is cut before an emoji, never through it
#[test]
fn a_long_result_is_cut_before_an_emoji() {
    reset_activity_ids();
    let agents = fold(&[
        activity("task.started", agent_task("t1", json!({}))),
        activity("task.completed", agent_task("t1", json!({ "status": "completed", "summary": format!("{}🙂 more text", "x".repeat(178)) }))),
    ]);
    assert_eq!(by_id(&agents, "t1").result, Some(format!("{}…", "x".repeat(178))));
}

/// a completion after a terminal task.updated still enriches result and usage
#[test]
fn a_completion_after_a_terminal_update_enriches() {
    reset_activity_ids();
    let agents = fold(&[
        activity("task.updated", agent_task("t1", json!({ "status": "completed" }))),
        activity("task.completed", agent_task("t1", json!({ "status": "completed", "summary": "the answer", "usage": { "totalTokens": 9 } }))),
    ]);
    let agent = by_id(&agents, "t1");
    assert_eq!(agent.result.as_deref(), Some("the answer"));
    assert_eq!(total_tokens(agent), Some(9));
}

/// reactivation increments the run count and clears the previous result
#[test]
fn reactivation_counts_and_clears_the_previous_result() {
    reset_activity_ids();
    let agents = fold(&[
        activity("task.started", agent_task("t1", json!({}))),
        activity("task.completed", agent_task("t1", json!({ "status": "completed", "summary": "run one" }))),
        activity("task.updated", agent_task("t1", json!({ "status": "running" }))),
    ]);
    let agent = by_id(&agents, "t1");
    assert_eq!(agent.status, Status::Running);
    assert_eq!(agent.activation_count, 2);
    assert_eq!(agent.result, None);
    assert_eq!(agent.completed_at, None);
}

/// idle is non-terminal: an idle agent resumes without losing identity
#[test]
fn an_idle_agent_resumes_without_losing_identity() {
    reset_activity_ids();
    let agents = fold(&[
        activity("task.started", agent_task("t1", json!({ "title": "Child" }))),
        activity("task.updated", agent_task("t1", json!({ "status": "idle" }))),
        activity("task.started", agent_task("t1", json!({}))),
    ]);
    let agent = by_id(&agents, "t1");
    assert_eq!(agent.status, Status::Running);
    assert_eq!(agent.title, "Child");
    assert_eq!(agent.activation_count, 2);
}

/// usage max-merges field-wise and a partial terminal frame keeps the breakdown
#[test]
fn usage_max_merges_field_wise() {
    reset_activity_ids();
    let agents = fold(&[
        activity("task.progress", agent_task("t1", json!({ "usage": { "totalTokens": 100, "inputTokens": 60, "outputTokens": 40 } }))),
        // A late duplicate must not shrink or double-count.
        activity("task.progress", agent_task("t1", json!({ "usage": { "totalTokens": 90, "inputTokens": 10, "outputTokens": 5 } }))),
        activity("task.completed", agent_task("t1", json!({ "status": "completed", "usage": { "totalTokens": 150 } }))),
    ]);
    assert_eq!(
        by_id(&agents, "t1").usage,
        Some(SubagentUsage { total_tokens: 150, input_tokens: Some(60), output_tokens: Some(40), ..Default::default() })
    );
}

/// metadata is never downgraded to null by a later partial event
#[test]
fn metadata_is_never_downgraded() {
    reset_activity_ids();
    let agents = fold(&[
        activity("task.started", agent_task("t1", json!({ "title": "Reviewer", "model": "opus", "role": "review" }))),
        activity("task.progress", agent_task("t1", json!({}))),
    ]);
    let agent = by_id(&agents, "t1");
    assert_eq!(agent.title, "Reviewer");
    assert_eq!(agent.model.as_deref(), Some("opus"));
    assert_eq!(agent.role.as_deref(), Some("review"));
}

/// tool.progress is the agent-owned heartbeat and never creates a row
#[test]
fn tool_progress_never_creates_a_row() {
    reset_activity_ids();
    let orphan = fold(&[activity("tool.progress", json!({ "taskId": "ghost", "toolName": "Bash" }))]);
    assert!(orphan.is_empty());

    reset_activity_ids();
    let agents = fold(&[
        activity("task.started", agent_task("t1", json!({}))),
        activity("tool.progress", json!({ "taskId": "t1", "toolName": "Bash" })),
    ]);
    assert_eq!(by_id(&agents, "t1").last_tool_name.as_deref(), Some("Bash"));
}

/// provider endedAt wins over ingestion time on the settling transition
#[test]
fn provider_ended_at_wins_on_the_settling_transition() {
    reset_activity_ids();
    let agents = fold(&[
        activity("task.started", agent_task("t1", json!({}))),
        activity("task.updated", agent_task("t1", json!({ "status": "completed", "endedAt": "2020-01-01T00:00:00.000Z" }))),
    ]);
    assert_eq!(by_id(&agents, "t1").completed_at.as_deref(), Some("2020-01-01T00:00:00.000Z"));
}

/// a non-http session url is dropped at the fold boundary
#[test]
fn a_non_http_session_url_is_dropped() {
    reset_activity_ids();
    let agents = fold(&[activity(
        "task.started",
        agent_task("t1", json!({ "runHandles": { "runId": "r", "sessionUrl": "javascript:alert(1)" } })),
    )]);
    assert_eq!(by_id(&agents, "t1").run_handles, Some(TaskRunHandles { run_id: Some("r".into()), ..Default::default() }));
}

/// malformed rows are skipped individually without failing the fold
#[test]
fn malformed_rows_are_skipped_individually() {
    reset_activity_ids();
    let agents = fold(&[
        activity("task.started", Value::Null),
        activity("task.started", json!("nope")),
        activity("task.started", json!({ "agentKind": "agent" })),
        activity("task.started", agent_task("t1", json!({}))),
    ]);
    assert_eq!(ids(&agents), ["t1"]);
}

// --- differs from T3: background rows are listed, not dropped ---

/// background rows join the roster, stamped agentKind background
#[test]
fn background_rows_join_the_roster() {
    reset_activity_ids();
    let agents = fold(&[
        activity("task.started", json!({ "taskId": "shell-1", "agentKind": "background", "title": "Run dev" })),
        activity("task.started", agent_task("t1", json!({ "title": "Reviewer" }))),
    ]);
    let kinds: Vec<_> = agents.iter().map(|agent| (agent.id.as_str(), agent.agent_kind.as_str())).collect();
    assert_eq!(kinds, [("shell-1", "background"), ("t1", "agent")]);
}

/// an unstamped row is background, and a later agent stamp promotes it
#[test]
fn a_later_agent_stamp_promotes_an_unstamped_row() {
    reset_activity_ids();
    let unstamped = activity("task.started", json!({ "taskId": "t1" }));
    assert_eq!(by_id(&fold(std::slice::from_ref(&unstamped)), "t1").agent_kind, RuntimeSubagentAgentKind::Background);
    let agents = fold(&[unstamped, activity("task.progress", agent_task("t1", json!({ "summary": "now known to be an agent" })))]);
    assert_eq!(by_id(&agents, "t1").agent_kind, RuntimeSubagentAgentKind::Agent);
}

/// a stampless later row never demotes a known agent
#[test]
fn a_stampless_later_row_never_demotes() {
    reset_activity_ids();
    let agents = fold(&[
        activity("task.started", agent_task("t1", json!({}))),
        activity("task.completed", json!({ "taskId": "t1", "status": "completed" })),
    ]);
    let agent = by_id(&agents, "t1");
    assert_eq!(agent.agent_kind, RuntimeSubagentAgentKind::Agent);
    assert_eq!(agent.status, Status::Completed);
}

/// a scheduled prompt folds to a loop row and an autonomous goal to a goal row, both background
#[test]
fn a_scheduled_prompt_is_a_loop_and_a_goal_a_goal() {
    reset_activity_ids();
    let started = |id: &str, task_type: &str, title: &str| {
        activity("task.started", json!({ "taskId": id, "agentKind": "background", "taskType": task_type, "title": title }))
    };
    let agents = fold(&[
        started("loop-1", "scheduled", "Every 1 minute: tick"),
        started("goal:g1", "goal", "Ship it"),
        started("shell-1", "local_bash", "Run dev"),
        // A later row without its type keeps the row's kind: kinds are sticky.
        activity("task.progress", json!({ "taskId": "loop-1", "agentKind": "background", "summary": "Fired once" })),
    ]);
    let kinds: Vec<_> = agents.iter().map(|agent| (agent.id.as_str(), agent.kind.as_str(), agent.agent_kind.as_str())).collect();
    assert_eq!(kinds, [("loop-1", "loop", "background"), ("goal:g1", "goal", "background"), ("shell-1", "subagent", "background")]);
}

/// a loop and a goal drive work and are no work of their own: never counted, never token-summed
#[test]
fn a_loop_and_a_goal_are_never_counted() {
    reset_activity_ids();
    let agents = fold(&[
        activity("task.started", json!({ "taskId": "loop-1", "agentKind": "background", "taskType": "scheduled" })),
        activity("task.started", json!({ "taskId": "goal:g1", "agentKind": "background", "taskType": "goal" })),
        // The goal's count is everything its turns and agents spent: summing it with theirs would count those tokens twice.
        activity(
            "task.progress",
            json!({ "taskId": "goal:g1", "agentKind": "background", "taskType": "goal", "usage": { "totalTokens": 900 } }),
        ),
        activity("task.progress", agent_task("t1", json!({ "usage": { "totalTokens": 40 } }))),
    ]);
    let model = derive_agent_panel_model(&agents);
    assert_eq!(ids(&model.direct_agents), ["loop-1", "goal:g1", "t1"], "listed all the same");
    assert_eq!(model.total_tokens, 40);
    assert_eq!(model.running_count, 1);
    assert_eq!(model.live_count, 1);
}

/// a stop that left the task's process running is marked, and a new run forgets it
#[test]
fn a_stop_that_left_the_process_running_is_marked() {
    reset_activity_ids();
    let note = "Left running when the agent host stopped — stop it from Settings → System.";
    let has_marker = |agent: &RuntimeSubagent| serde_json::to_value(agent).unwrap().get("leftRunning").is_some();
    let background = |id: &str, extra: Value| merged(json!({ "taskId": id, "agentKind": "background" }), extra);
    let agents = fold(&[
        activity("task.started", background("shell-1", json!({ "title": "pnpm dev" }))),
        activity("task.completed", background("shell-1", json!({ "status": "stopped", "summary": note, "leftRunning": true }))),
        activity("task.started", background("shell-2", json!({ "title": "vite" }))),
        // Any other completion summary is no such marker: the CLI's own words, its output's line.
        activity("task.completed", background("shell-2", json!({ "status": "stopped", "summary": "VITE v5.4.0 ready in 312 ms" }))),
    ]);
    assert_eq!(by_id(&agents, "shell-1").left_running, Some(true));
    assert_eq!(by_id(&agents, "shell-1").result.as_deref(), Some(note));
    assert!(!has_marker(by_id(&agents, "shell-2")));

    // The CLI reports it running again (a revived shell): a new run, no marker.
    let revived = fold(&[
        activity("task.started", background("shell-1", json!({ "title": "pnpm dev", "toolUseId": "call-1" }))),
        activity("task.completed", background("shell-1", json!({ "status": "stopped", "summary": note, "leftRunning": true }))),
        activity("task.progress", background("shell-1", json!({ "status": "running", "summary": "listening" }))),
    ]);
    assert_eq!(by_id(&revived, "shell-1").status, Status::Running);
    assert!(!has_marker(by_id(&revived, "shell-1")));
}

// --- session liveness ---

/// a dead session interrupts live rows but preserves idle and settled
#[test]
fn a_dead_session_interrupts_live_rows_only() {
    reset_activity_ids();
    let rows = [
        activity("task.started", agent_task("live", json!({}))),
        activity("task.started", agent_task("waiting", json!({}))),
        activity("task.updated", agent_task("waiting", json!({ "status": "waiting" }))),
        activity("task.started", agent_task("idle", json!({}))),
        activity("task.updated", agent_task("idle", json!({ "status": "idle" }))),
        activity("task.started", agent_task("done", json!({}))),
        activity("task.completed", agent_task("done", json!({ "status": "completed" }))),
    ];
    let live = fold_subagent_activities(&rows, RosterOptions { session_live: Some(true) });
    assert_eq!(by_id(&live, "live").status, Status::Running);

    let dead = fold_subagent_activities(&rows, RosterOptions { session_live: Some(false) });
    assert_eq!(by_id(&dead, "live").status, Status::Interrupted);
    assert_eq!(by_id(&dead, "waiting").status, Status::Interrupted);
    assert_eq!(by_id(&dead, "idle").status, Status::Idle, "a resumable child stays resumable");
    assert_eq!(by_id(&dead, "done").status, Status::Completed);
    assert!(by_id(&dead, "live").completed_at.is_some());
}

// --- workflows ---

fn workflow_rows() -> Vec<Row> {
    let phases = json!([{ "index": 0, "title": "Plan" }]);
    vec![
        activity("task.started", agent_task("wf", json!({ "taskType": "local_workflow", "workflowName": "Ship it", "phases": phases }))),
        activity("task.started", agent_task("m1", json!({ "parentAgentId": "wf", "phaseIndex": 0, "agentIndex": 0 }))),
        activity("task.started", agent_task("m2", json!({ "parentAgentId": "wf", "phaseIndex": 0, "agentIndex": 1 }))),
    ]
}

/// a settled coordinator cascades onto members with no terminal row
#[test]
fn a_settled_coordinator_cascades_onto_members() {
    reset_activity_ids();
    let mut rows = workflow_rows();
    rows.push(activity("task.completed", agent_task("m1", json!({ "status": "completed" }))));
    rows.push(activity("task.completed", agent_task("wf", json!({ "status": "failed" }))));
    let agents = fold(&rows);
    assert_eq!(by_id(&agents, "wf").status, Status::Failed);
    assert_eq!(by_id(&agents, "m1").status, Status::Completed, "a member's own outcome is kept");
    assert_eq!(by_id(&agents, "m2").status, Status::Interrupted);
}

/// an attempt bump reactivates the same workflow slot exactly once
#[test]
fn an_attempt_bump_reactivates_the_slot_once() {
    reset_activity_ids();
    let agents = fold(&[
        activity("task.started", agent_task("m1", json!({ "parentAgentId": "wf", "attempt": 1 }))),
        activity("task.completed", agent_task("m1", json!({ "status": "failed", "summary": "nope" }))),
        activity("task.updated", agent_task("m1", json!({ "attempt": 2, "status": "running" }))),
    ]);
    let agent = by_id(&agents, "m1");
    assert_eq!(agent.attempt, Some(2));
    assert_eq!(agent.activation_count, 2);
    assert_eq!(agent.error, None);
    assert_eq!(agent.status, Status::Running);
}

/// deriveAgentPanelModel groups members by phase and keeps direct spawns
#[test]
fn the_panel_model_groups_members_by_phase() {
    reset_activity_ids();
    let mut rows = workflow_rows();
    rows.push(activity("task.started", agent_task("solo", json!({}))));
    let model = derive_agent_panel_model(&fold(&rows));
    assert_eq!(model.workflows.len(), 1);
    let group = &model.workflows[0];
    assert_eq!(group.workflow.id, "wf");
    let phases: Vec<_> = group.phases.iter().map(|phase| (phase.index, phase.state, phase.members.len())).collect();
    assert_eq!(phases, [(0, AgentPanelPhaseState::Running, 2)]);
    assert_eq!(ids(&model.direct_agents), ["solo"]);
    assert!(model.has_agents);
}

/// a member with an unknown phase index lands in unphasedMembers, never vanishes
#[test]
fn a_member_with_an_unknown_phase_is_unphased() {
    reset_activity_ids();
    let mut rows = workflow_rows();
    rows.push(activity("task.started", agent_task("m3", json!({ "parentAgentId": "wf", "phaseIndex": 7 }))));
    let model = derive_agent_panel_model(&fold(&rows));
    assert_eq!(ids(&model.workflows[0].unphased_members), ["m3"]);
}

/// a pending workflow member counts as active work in its phase
#[test]
fn a_pending_member_counts_as_active_work() {
    reset_activity_ids();
    let model = derive_agent_panel_model(&fold(&[
        activity("task.started", agent_task("wf", json!({ "taskType": "local_workflow" }))),
        activity("task.updated", agent_task("m1", json!({ "parentAgentId": "wf", "phaseIndex": 0, "status": "pending" }))),
    ]));
    // `pending` is an active status, so the phase is running, but a phase with NO members must stay pending.
    let phase = &model.workflows[0].phases[0];
    assert_eq!(phase.state, AgentPanelPhaseState::Running);
    assert_eq!(phase.active_count, 1);
}

/// a workflow coordinator with members is not counted or token-summed
#[test]
fn a_coordinator_with_members_is_not_counted() {
    reset_activity_ids();
    let mut rows = workflow_rows();
    for (id, tokens) in [("wf", 100), ("m1", 10), ("m2", 20)] {
        rows.push(activity("task.progress", agent_task(id, json!({ "usage": { "totalTokens": tokens } }))));
    }
    let model = derive_agent_panel_model(&fold(&rows));
    assert_eq!(model.total_tokens, 30);
    assert_eq!(model.running_count, 2);
    assert_eq!(model.live_count, 2);
}

/// an orphaned member falls back to the direct list
#[test]
fn an_orphaned_member_falls_back_to_the_direct_list() {
    reset_activity_ids();
    let model = derive_agent_panel_model(&fold(&[activity("task.started", agent_task("m1", json!({ "parentAgentId": "gone" })))]));
    assert_eq!(ids(&model.direct_agents), ["m1"]);
}

/// direct agents stay in first-seen order as their activity changes
#[test]
fn direct_agents_stay_in_first_seen_order() {
    reset_activity_ids();
    let agents = fold(&[
        activity("task.started", agent_task("a", json!({}))),
        activity("task.started", agent_task("b", json!({}))),
        activity("task.completed", agent_task("a", json!({ "status": "completed" }))),
        activity("task.progress", agent_task("b", json!({ "summary": "still going" }))),
    ]);
    assert_eq!(ids(&derive_agent_panel_model(&agents).direct_agents), ["a", "b"]);
}

/// counts split waiting and idle out of running and settled
#[test]
fn counts_split_waiting_and_idle() {
    reset_activity_ids();
    let rows = [("r", "running"), ("w", "waiting"), ("i", "idle"), ("d", "completed")]
        .map(|(id, status)| activity("task.updated", agent_task(id, json!({ "status": status }))));
    let model = derive_agent_panel_model(&fold(&rows));
    assert_eq!([model.running_count, model.waiting_count, model.idle_count, model.settled_count, model.live_count], [1, 1, 1, 1, 2]);
}

/// 120 tasks: t000 running, t001 idle, the others settled.
fn crowd() -> Vec<Row> {
    let mut rows = Vec::new();
    for i in 0..120 {
        let id = format!("t{i:03}");
        rows.push(activity("task.started", agent_task(&id, json!({}))));
        if i == 1 {
            rows.push(activity("task.updated", agent_task(&id, json!({ "status": "idle" }))));
        } else if i > 1 {
            rows.push(activity("task.completed", agent_task(&id, json!({ "status": "completed" }))));
        }
    }
    rows
}

/// the cap evicts by rank but returns survivors in first-seen order
#[test]
fn the_cap_evicts_by_rank_and_keeps_first_seen_order() {
    reset_activity_ids();
    let agents = fold(&crowd());
    assert_eq!(agents.len(), 100);
    let expected: Vec<String> = [0, 1].into_iter().chain(22..120).map(|i| format!("t{i:03}")).collect();
    assert_eq!(ids(&agents), expected, "older running/idle tasks survive ahead of newer settled tasks, in original order");
}

/// a resume reopens even when the NEW run's in-place progress row precedes the OLD run's terminal row
#[test]
fn a_resume_reopens_past_an_in_place_progress_row() {
    // Progress rows carry STABLE ids (`task-progress:…`, `task-usage:…`) and are replaced in place, so in list order the
    // relaunched run's progress row, already naming the NEW launching call, sits BEFORE the old run's `stopped` row. The
    // launching call is therefore read off start rows only.
    reset_activity_ids();
    let agents = fold(&[
        activity("task.started", agent_task("t1", json!({ "title": "Backend", "toolUseId": "toolu_old" }))),
        // The in-place row: its position is its FIRST emission's, its content the latest.
        activity_with_id(
            "task.progress",
            agent_task("t1", json!({ "summary": "Confirming test tables", "toolUseId": "toolu_new", "usageSnapshot": true })),
            "task-usage:thread:t1",
        ),
        // The resumed CLI's notice for the run the restart killed: no launching call on it.
        activity("task.completed", agent_task("t1", json!({ "status": "stopped", "summary": "didn't finish" }))),
        // The relaunch under the same task id, by a new tool call.
        activity("task.started", agent_task("t1", json!({ "title": "Backend", "toolUseId": "toolu_new", "isBackgrounded": true }))),
    ]);
    let agent = by_id(&agents, "t1");
    assert_eq!(agent.status, Status::Running, "the relaunched run is live, not the killed one");
    assert_eq!(agent.activation_count, 2);
    assert_eq!(agent.completed_at, None);
    assert_eq!(agent.result, None, "the 'didn't finish' notice does not label the new run");

    // The same shape, but the start row names the OLD call: a late delivery, no reopen.
    reset_activity_ids();
    let late = fold(&[
        activity("task.started", agent_task("t1", json!({ "title": "Backend", "toolUseId": "toolu_old" }))),
        activity_with_id(
            "task.progress",
            agent_task("t1", json!({ "summary": "Confirming", "toolUseId": "toolu_old", "usageSnapshot": true })),
            "task-usage:thread:t1",
        ),
        activity("task.completed", agent_task("t1", json!({ "status": "stopped", "summary": "didn't finish" }))),
        activity("task.started", agent_task("t1", json!({ "title": "Backend", "toolUseId": "toolu_old" }))),
    ]);
    assert_eq!(by_id(&late, "t1").status, Status::Interrupted);
    assert_eq!(by_id(&late, "t1").activation_count, 1);
}

/// a resume reopens a task whose launch this list never held
#[test]
fn a_resume_reopens_a_task_whose_launch_was_never_held() {
    // The resumed CLI's `stopped` notice is the task's FIRST row when the list begins after the launch, so no start row ever
    // named the killed run's launching call. The relaunch names one, and with no start of the task in the list that alone is the
    // resume.
    reset_activity_ids();
    let agents = fold(&[
        activity("task.completed", agent_task("t1", json!({ "status": "stopped", "summary": "didn't finish" }))),
        activity("task.started", agent_task("t1", json!({ "title": "BI simulator", "toolUseId": "toolu_new" }))),
        activity("task.progress", agent_task("t1", json!({ "summary": "Running git status", "toolUseId": "toolu_new" }))),
    ]);
    let agent = by_id(&agents, "t1");
    assert_eq!(agent.status, Status::Running, "the relaunched run is live");
    assert_eq!(agent.completed_at, None);
    assert_eq!(agent.result, None, "the 'didn't finish' notice does not label the new run");
    assert_eq!(agent.progress.as_deref(), Some("Running git status"));

    // A start that named no call is still a start of the settled run: the row that then names one only records it (the agent
    // host's `legacyLaunchStarts`), and the next start naming another reopens.
    reset_activity_ids();
    let mut legacy = vec![
        activity("task.started", agent_task("t1", json!({ "title": "Legacy" }))),
        activity("task.completed", agent_task("t1", json!({ "status": "completed", "summary": "done" }))),
        activity("task.started", agent_task("t1", json!({ "title": "Legacy", "toolUseId": "legacy-launch:t1" }))),
    ];
    assert_eq!(by_id(&fold(&legacy), "t1").status, Status::Completed);
    assert_eq!(by_id(&fold(&legacy), "t1").activation_count, 1);
    legacy.push(activity("task.started", agent_task("t1", json!({ "title": "Legacy", "toolUseId": "toolu_new" }))));
    let relaunched = fold(&legacy);
    assert_eq!(by_id(&relaunched, "t1").status, Status::Running);
    assert_eq!(by_id(&relaunched, "t1").activation_count, 2);
}

// --- a Claude `Workflow` run, as the adapter reports it ---
//
// A coordinator (`local_workflow`) with 1-based phases, and one member per agent slot, `<coordinator>:wf:<n>` (1-based, stable
// across retries), whose rows carry an explicit status and name the coordinator their parent.

const WF: &str = "wvg2ao9ra";

fn slot(n: i64) -> String {
    format!("{WF}:wf:{n}")
}

fn claude_coordinator(extra: Value) -> Value {
    let base = agent_task(
        WF,
        json!({
            "taskType": "local_workflow",
            "workflowName": "jasper-understand-research",
            "title": "Understand the research",
            "phases": [{ "index": 1, "title": "Gather" }, { "index": 2, "title": "Combine" }],
            "runHandles": { "runId": "run-1", "scriptPath": "/tmp/wf.js", "transcriptDir": "/tmp/wf" }
        }),
    );
    merged(base, extra)
}

fn claude_member(n: i64, extra: Value) -> Value {
    let base = agent_task(
        &slot(n),
        json!({
            "taskType": "workflow_agent",
            "parentAgentId": WF,
            "agentIndex": n,
            "phaseIndex": if n < 3 { 1 } else { 2 },
            "phaseTitle": if n < 3 { "Gather" } else { "Combine" },
            "attempt": 1,
            "title": match n { 1 => "analyze:fframes", 2 => "analyze:codecs", _ => "combine" },
            "model": "claude-opus-5-5",
            "timelineBypass": true
        }),
    );
    merged(base, extra)
}

fn claude_workflow_run() -> Vec<Row> {
    vec![
        activity("task.started", claude_coordinator(json!({ "prompt": "export default async function run() {}" }))),
        activity("task.progress", claude_member(1, json!({ "status": "running", "lastToolName": "Read" }))),
        activity("task.progress", claude_member(2, json!({ "status": "pending" }))),
        activity("task.progress", claude_member(3, json!({ "status": "pending" }))),
        activity(
            "task.progress",
            claude_member(
                1,
                json!({
                    "status": "running",
                    "summary": "reading frames",
                    "lastToolName": "Grep",
                    "usage": { "totalTokens": 1200, "toolUses": 4, "durationMs": 9000 }
                }),
            ),
        ),
        activity("task.progress", claude_coordinator(json!({ "usage": { "totalTokens": 5000 } }))),
    ]
}

fn fold_after_claude_run(more: impl IntoIterator<Item = (&'static str, Value)>) -> Vec<Rc<RuntimeSubagent>> {
    let mut rows = claude_workflow_run();
    rows.extend(more.into_iter().map(|(kind, payload)| activity(kind, payload)));
    fold(&rows)
}

/// a Claude workflow folds into one group with its 1-based phases
#[test]
fn a_claude_workflow_folds_into_one_group() {
    reset_activity_ids();
    let model = derive_agent_panel_model(&fold(&claude_workflow_run()));
    let phases: Vec<_> = model.workflows[0].phases.iter().map(|phase| (phase.index, phase.title.as_str(), ids(&phase.members))).collect();
    let (one, two, three) = (slot(1), slot(2), slot(3));
    assert_eq!(phases, [(1, "Gather", vec![one.as_str(), two.as_str()]), (2, "Combine", vec![three.as_str()])]);
}

/// a retried workflow slot reopens on its new attempt's start, exactly once
#[test]
fn a_retried_slot_reopens_exactly_once() {
    reset_activity_ids();
    let mut rows = claude_workflow_run();
    rows.extend([
        activity("task.progress", claude_member(2, json!({ "status": "running" }))),
        activity("task.completed", claude_member(2, json!({ "status": "failed", "summary": "rate limited" }))),
        // The retry: same slot, same (or no) launching call, the next attempt.
        activity("task.started", claude_member(2, json!({ "attempt": 2, "prompt": "try again" }))),
    ]);
    let agents = fold(&rows);
    let started = by_id(&agents, &slot(2));
    assert_eq!(started.status, Status::Running, "the retry's start alone reopens the slot");
    assert_eq!(started.activation_count, 2);

    rows.push(activity("task.progress", claude_member(2, json!({ "attempt": 2, "status": "running" }))));
    let agents = fold(&rows);
    let retried = by_id(&agents, &slot(2));
    assert_eq!(retried.status, Status::Running);
    assert_eq!(retried.attempt, Some(2));
    assert_eq!(retried.activation_count, 2);
    assert_eq!(retried.error, None, "the failed attempt's error does not label the retry");
    assert_eq!(retried.completed_at, None);
}

/// a later attempt's end settles a slot whose retry start was never seen
#[test]
fn a_later_attempts_end_settles_the_slot() {
    reset_activity_ids();
    let agents = fold_after_claude_run([
        ("task.completed", claude_member(2, json!({ "status": "failed", "summary": "rate limited" }))),
        ("task.completed", claude_member(2, json!({ "attempt": 2, "status": "completed", "summary": "done" }))),
    ]);
    let slot = by_id(&agents, &slot(2));
    assert_eq!(slot.status, Status::Completed);
    assert_eq!(slot.result.as_deref(), Some("done"));
    assert_eq!(slot.error, None);
    assert!(slot.completed_at.is_some());
}

/// a late duplicate of the same attempt's start does not reopen a settled slot
#[test]
fn a_late_duplicate_start_does_not_reopen_a_slot() {
    reset_activity_ids();
    let agents = fold_after_claude_run([
        ("task.completed", claude_member(1, json!({ "status": "completed" }))),
        ("task.started", claude_member(1, json!({}))),
    ]);
    assert_eq!(by_id(&agents, &slot(1)).status, Status::Completed);
    assert_eq!(by_id(&agents, &slot(1)).activation_count, 1);
}

/// settled workflow members finish their phases
#[test]
fn settled_members_finish_their_phases() {
    reset_activity_ids();
    let model = derive_agent_panel_model(&fold_after_claude_run([
        ("task.completed", claude_member(1, json!({ "status": "completed" }))),
        ("task.completed", claude_member(2, json!({ "status": "failed" }))),
        ("task.completed", claude_coordinator(json!({ "status": "stopped" }))),
    ]));
    let states: Vec<_> = model.workflows[0].phases.iter().map(|phase| phase.state).collect();
    assert_eq!(states, [AgentPanelPhaseState::Done, AgentPanelPhaseState::Done]);
}

/// a coordinator with no member rows yet stands for the run
#[test]
fn a_coordinator_with_no_members_stands_for_the_run() {
    reset_activity_ids();
    let model = derive_agent_panel_model(&fold(&[
        activity("task.started", claude_coordinator(json!({}))),
        activity("task.progress", claude_coordinator(json!({ "usage": { "totalTokens": 300 } }))),
    ]));
    let phases: Vec<_> = model.workflows[0].phases.iter().map(|phase| (phase.index, phase.state)).collect();
    assert_eq!(phases, [(1, AgentPanelPhaseState::Pending), (2, AgentPanelPhaseState::Pending)]);
    assert_eq!(model.running_count, 1, "it is the only thing known to be working");
    assert_eq!(model.total_tokens, 300);
}

/// missing coordinator phases are reconstructed from member metadata
#[test]
fn missing_phases_are_reconstructed_from_members() {
    for base in [0, 1] {
        reset_activity_ids();
        let member = |id: &str, phase: i64, extra: Value| {
            let payload = json!({ "parentAgentId": "wf", "phaseIndex": phase, "status": "running" });
            activity("task.progress", agent_task(id, merged(payload, extra)))
        };
        let model = derive_agent_panel_model(&fold(&[
            activity("task.started", agent_task("wf", json!({ "taskType": "local_workflow" }))),
            member("m1", base, json!({})),
            member("m2", base + 1, json!({})),
            member("m3", base + 1, json!({ "phaseTitle": "Combine" })),
        ]));
        let group = &model.workflows[0];
        let phases: Vec<_> = group.phases.iter().map(|phase| (phase.index, ids(&phase.members))).collect();
        assert_eq!(phases, [(base, vec!["m1"]), (base + 1, vec!["m2", "m3"])], "base {base}");
        assert_eq!(group.phases[1].title, "Combine");
    }
}

// --- /task/stop: which rows a single Stop may name ---

/// taskStopRefusal: a live workflow run, subagent or shell can be stopped
#[test]
fn task_stop_a_live_run_subagent_or_shell_can_be_stopped() {
    reset_activity_ids();
    let agents = fold(&[
        activity("task.started", claude_coordinator(json!({}))),
        activity("task.progress", claude_member(1, json!({ "status": "running" }))),
        activity("task.started", agent_task("sub-1", json!({ "title": "Reviewer" }))),
        activity("task.started", json!({ "taskId": "sh-1", "agentKind": "background", "taskType": "local_bash", "title": "pnpm dev" })),
    ]);
    assert_eq!(task_stop_refusal(&agents, WF), None);
    assert_eq!(task_stop_refusal(&agents, "sub-1"), None);
    assert_eq!(task_stop_refusal(&agents, "sh-1"), None);
}

/// taskStopRefusal: a workflow's member is refused, even once its coordinator is gone
#[test]
fn task_stop_a_workflows_member_is_refused() {
    reset_activity_ids();
    let mut rows = vec![
        activity("task.started", claude_coordinator(json!({}))),
        activity("task.progress", claude_member(1, json!({ "status": "running" }))),
    ];
    rows.extend(workflow_rows());
    let mut agents = fold(&rows);
    assert!(task_stop_refusal(&agents, &slot(1)).is_some());
    // A member of another adapter's workflow: its parent is a workflow row.
    assert!(task_stop_refusal(&agents, "m1").is_some());
    // The member's synthetic id alone says so when the coordinator was evicted.
    agents.retain(|agent| agent.id != WF);
    assert!(task_stop_refusal(&agents, &slot(1)).is_some());
}

/// taskStopRefusal: an unknown, a settled or a driver row is refused
#[test]
fn task_stop_an_unknown_settled_or_driver_row_is_refused() {
    reset_activity_ids();
    let agents = fold(&[
        activity("task.started", claude_coordinator(json!({}))),
        activity("task.completed", claude_coordinator(json!({ "status": "stopped" }))),
        activity("task.started", json!({ "taskId": "loop-1", "agentKind": "background", "taskType": "scheduled", "title": "tick" })),
    ]);
    assert!(task_stop_refusal(&agents, "nope").is_some());
    assert!(task_stop_refusal(&agents, WF).is_some());
    assert!(task_stop_refusal(&agents, "loop-1").is_some());
}

// --- what the TS suite leaves uncovered (expected values read off the TS fold) ---

/// A row as it goes out: TS's key order, `leftRunning` last, and every odd field of a payload read as absent.
#[test]
fn a_row_goes_out_as_ts_writes_it() {
    reset_activity_ids();
    let agents = fold(&[
        activity(
            "task.started",
            json!({
                "taskId": " s1 ", "agentKind": "background", "description": " dev ", "isBackgrounded": "yes", "agentIndex": -1,
                "attempt": null, "parentAgentId": null, "exitCode": 1.5,
                "phases": [{ "index": 2, "title": "B" }, 7, { "index": 1, "title": " A " }, { "index": "x", "title": "C" }],
                "runHandles": { "runId": " r ", "scriptPath": "/s" }
            }),
        ),
        activity(
            "task.progress",
            json!({
                "taskId": "s1", "isBackgrounded": false, "lastToolName": "Bash", "usage": { "totalTokens": -1 },
                "typedUsage": { "totalTokens": 5, "toolUses": "2", "durationMs": 7 },
                "runHandles": { "runId": "", "sessionUrl": "HTTPS://x/1" }
            }),
        ),
        activity("tool.progress", json!({ "taskId": "s1", "toolName": "Bash" })),
        activity("task.completed", json!({ "taskId": "s1", "status": "stopped", "summary": "left", "leftRunning": true, "exitCode": -9 })),
    ]);
    assert_eq!(
        rt::json::stringify(&agents),
        concat!(
            r#"[{"id":"s1","kind":"workflow_agent","agentKind":"background","title":"dev","role":null,"model":null,"effort":null,"#,
            r#""status":"interrupted","activationCount":1,"usage":{"totalTokens":5,"durationMs":7},"progress":null,"#,
            r#""lastToolName":"Bash","result":"left","error":null,"outputFile":null,"exitCode":-9,"isBackgrounded":false,"#,
            r#""parentAgentId":null,"agentIndex":null,"phaseIndex":null,"phaseTitle":null,"attempt":null,"workflowName":null,"#,
            r#""phases":[{"index":1,"title":"A"},{"index":2,"title":"B"}],"#,
            r#""runHandles":{"runId":"r","scriptPath":"/s","sessionUrl":"HTTPS://x/1"},"#,
            r#""recentActivity":[{"at":"2026-01-01T00:00:02.000Z","summary":"▸ Bash"}],"firstSeenAt":"2026-01-01T00:00:01.000Z","#,
            r#""startedAt":"2026-01-01T00:00:01.000Z","completedAt":"2026-01-01T00:00:04.000Z","#,
            r#""updatedAt":"2026-01-01T00:00:04.000Z","leftRunning":true}]"#
        )
    );
}

/// `{ ...runHandles, ...named }`: a handle a later payload names first comes last, and one it renames keeps its place.
#[test]
fn a_run_handle_named_later_comes_last() {
    reset_activity_ids();
    let agents = fold(&[
        activity("task.started", agent_task("t1", json!({ "runHandles": { "sessionUrl": "https://x/1" } }))),
        activity("task.progress", agent_task("t1", json!({ "runHandles": { "scriptPath": "/s", "sessionUrl": "https://x/2" } }))),
        activity("task.progress", agent_task("t1", json!({ "runHandles": { "runId": "r" } }))),
    ]);
    assert_eq!(
        rt::json::stringify(&by_id(&agents, "t1").run_handles),
        r#"{"sessionUrl":"https://x/2","scriptPath":"/s","runId":"r"}"#
    );
}

/// Recent activity keeps the last six lines, and a summary is cut to 180 UTF-16 units, the ellipsis included.
#[test]
fn recent_activity_and_summaries_are_bounded() {
    reset_activity_ids();
    let long = format!("{}{}", "\u{1F600}".repeat(50), "é".repeat(81));
    let mut summaries: Vec<String> = (0..7).map(|n| n.to_string()).collect();
    summaries.push(long);
    let rows: Vec<Row> =
        summaries.iter().map(|summary| activity("task.progress", agent_task("t1", json!({ "summary": summary })))).collect();
    let agents = fold(&rows);
    let agent = by_id(&agents, "t1");
    let cut = format!("{}{}…", "\u{1F600}".repeat(50), "é".repeat(79));
    let lines: Vec<&str> = agent.recent_activity.iter().map(|entry| entry.summary.as_str()).collect();
    assert_eq!(lines, ["2", "3", "4", "5", "6", cut.as_str()]);
    assert_eq!(agent.progress.as_deref(), Some(cut.as_str()));
}

/// A nested coordinator its parent's end settles passes that end on to its own members only when it comes after the parent.
#[test]
fn a_nested_coordinator_cascades_only_after_its_parent() {
    let wf = |id: &str, parent: Option<&str>| {
        let mut payload = json!({ "taskType": "local_workflow" });
        if let Some(parent) = parent {
            payload["parentAgentId"] = parent.into();
        }
        activity("task.started", agent_task(id, payload))
    };
    for (nested_first, member) in [(false, Status::Completed), (true, Status::Running)] {
        let mut rows = vec![wf("outer", None), wf("inner", Some("outer"))];
        if nested_first {
            rows.reverse();
        }
        rows.push(activity("task.started", agent_task("m", json!({ "parentAgentId": "inner" }))));
        rows.push(activity("task.completed", agent_task("outer", json!({ "status": "completed" }))));
        let agents = fold(&rows);
        assert_eq!(by_id(&agents, "inner").status, Status::Completed);
        assert_eq!(by_id(&agents, "inner").completed_at, by_id(&agents, "outer").completed_at);
        assert_eq!(by_id(&agents, "m").status, member, "nested first: {nested_first}");
    }
}

// --- the engine's invariant (no TS counterpart: the TS tests reach the engine only through the thread fold) ---

const READS: [RosterOptions; 2] = [RosterOptions { session_live: None }, RosterOptions { session_live: Some(false) }];

/// An engine grown one append at a time reads as the whole fold at every step, past the cap too, and never changes an engine it
/// grew from.
#[test]
fn an_appended_engine_reads_as_the_whole_fold() {
    let mut rows = claude_workflow_run();
    rows.push(activity("tool.progress", json!({ "taskId": "early", "toolName": "Bash" })));
    rows.push(activity("task.completed", claude_coordinator(json!({ "status": "stopped" }))));
    rows.push(activity("task.updated", agent_task(" early ", json!({ "status": "running" }))));
    rows.extend(crowd());
    let mut engines = vec![create_roster_engine(&[])];
    for row in &rows {
        engines.push(roster_engine_append(engines.last().unwrap(), row));
    }
    for (len, engine) in engines.iter().enumerate() {
        for options in READS {
            assert_eq!(roster_from_engine(engine, options), fold_subagent_activities(&rows[..len], options), "{len} rows, {options:?}");
        }
    }
    let ignored = activity("tool.started", json!({ "taskId": "t000" }));
    assert!(Rc::ptr_eq(&roster_engine_append(&engines[3], &ignored), &engines[3]));
}

/// A row replaced in place refolds its task alone; what the engine cannot place is refused.
#[test]
fn a_replaced_row_reads_as_the_whole_fold() {
    let mut rows = vec![
        activity("task.started", agent_task("a", json!({}))),
        activity("task.progress", agent_task("b", json!({ "summary": "one" }))),
        activity("task.progress", agent_task("a", json!({ "summary": "two" }))),
    ];
    let engine = create_roster_engine(&rows);
    let next = activity("task.progress", agent_task("b", json!({ "status": "waiting" })));
    let replaced = roster_engine_replace(&engine, &rows[1], &next).unwrap();
    let previous = std::mem::replace(&mut rows[1], next.clone());
    for options in READS {
        assert_eq!(roster_from_engine(&replaced, options), fold_subagent_activities(&rows, options));
    }

    let ignored = activity("tool.started", json!({}));
    assert!(Rc::ptr_eq(&roster_engine_replace(&engine, &ignored, &activity("tool.started", json!({}))).unwrap(), &engine));
    assert!(Rc::ptr_eq(&roster_engine_replace(&engine, &previous, &previous).unwrap(), &engine));
    let refused = |previous: &Row, next: &Row| roster_engine_replace(&engine, previous, next).is_none();
    assert!(refused(&previous, &ignored), "no longer a roster row");
    assert!(refused(&previous, &rows[2]), "another task");
    assert!(refused(&previous, &activity("task.updated", agent_task("b", json!({})))), "another kind");
    assert!(refused(&next, &previous), "a row the engine does not hold");
    let twice = roster_engine_append(&engine, &previous);
    assert!(roster_engine_replace(&twice, &previous, &next).is_none(), "held twice");
}

/// A task that did not change comes back as the same row on every read, moved by a post-pass or not.
#[test]
fn unchanged_tasks_keep_their_row() {
    let engine = create_roster_engine(&[
        activity("task.started", agent_task("a", json!({}))),
        activity("task.started", agent_task("b", json!({}))),
    ]);
    let grown = roster_engine_append(&engine, &activity("task.progress", agent_task("b", json!({ "summary": "on" }))));
    for options in READS {
        let (before, after) = (roster_from_engine(&engine, options), roster_from_engine(&grown, options));
        assert!(Rc::ptr_eq(&before[0], &after[0]));
        assert!(!Rc::ptr_eq(&before[1], &after[1]));
        assert!(Rc::ptr_eq(&after[1], &roster_from_engine(&grown, options)[1]));
    }
}
