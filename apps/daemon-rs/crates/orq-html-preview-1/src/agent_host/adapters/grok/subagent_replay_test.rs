//! Port of apps/daemon/src/agent-host/adapters/grok/subagent-replay.test.ts
//!
//! Replay tests on the 2026-09-25 captures (fixtures 15–23): real Grok subagent, background-task and monitor traffic folded through the REAL
//! normaliser, with turns opened the way the session opens them (`testing/capture_driver.rs`).
//!
//! What each capture pins is the fixtures README's observation of the same number range (37–47); the shapes are the CLI's own, not T3's or the
//! binary's strings. The rows are read as their JSON.
use super::fixtures::{agent_frames, read_capture};
use super::testing::capture_driver::{DriveCaptureOptions, drive_capture};
use rt::json;
use serde_json::{Value, json};
use std::collections::HashSet;
use std::rc::Rc;

/// A [`DrivenCapture`](super::testing::capture_driver::DrivenCapture), its events as JSON.
struct Run {
    events: Vec<Value>,
    turns: Vec<String>,
    session_id: String,
}
fn drive_with(file: &str, options: DriveCaptureOptions) -> Run {
    let driven = drive_capture(file, options);
    Run { events: driven.events.iter().map(json::to_value).collect(), turns: driven.turns, session_id: driven.session_id }
}
fn drive(file: &str) -> Run {
    drive_with(file, DriveCaptureOptions::default())
}

fn type_of(event: &Value) -> &str {
    event["type"].as_str().unwrap()
}
/// A payload field, `Null` when absent.
fn payload<'a>(event: &'a Value, key: &str) -> &'a Value {
    &event["payload"][key]
}

fn task_rows<'a>(events: impl IntoIterator<Item = &'a Value>, task_id: &str) -> Vec<&'a Value> {
    events.into_iter().filter(|event| type_of(event).starts_with("task.") && payload(event, "taskId") == task_id).collect()
}

/// `[type, status]` of a task's rows; no status on progress/update rows that carry none.
fn lifecycle(events: &[Value], task_id: &str) -> Vec<Value> {
    task_rows(events, task_id).into_iter().map(|event| json!([event["type"], payload(event, "status")])).collect()
}
/// The same without its progress rows.
fn ends_and_starts(events: &[Value], task_id: &str) -> Vec<Value> {
    lifecycle(events, task_id).into_iter().filter(|row| row[0] != "task.progress").collect()
}

fn only<'a>(events: impl IntoIterator<Item = &'a Value>, event_type: &str) -> Vec<&'a Value> {
    events.into_iter().filter(|event| type_of(event) == event_type).collect()
}

/// Every item-lifecycle row of one call.
fn call_rows<'a>(events: &'a [Value], call_id: &str) -> Vec<&'a Value> {
    events.iter().filter(|event| matches!(type_of(event), "item.started" | "item.updated" | "item.completed") && event["itemId"] == call_id).collect()
}

/// The assistant text an author streamed: `None` = the parent, else an agent's id.
fn text_of(events: &[Value], agent_id: Option<&str>, turn_id: Option<&str>) -> String {
    only(events, "content.delta")
        .into_iter()
        .filter(|event| payload(event, "streamKind") == "assistant_text")
        .filter(|event| event["agentId"].as_str() == agent_id)
        .filter(|event| turn_id.is_none() || event["turnId"].as_str() == turn_id)
        .map(|event| payload(event, "delta").as_str().unwrap())
        .collect()
}

fn unmapped(run: &Run) -> Vec<String> {
    only(&run.events, "runtime.warning")
        .into_iter()
        .filter(|event| payload(event, "message").as_str().unwrap().contains("unmapped"))
        .map(|event| format!("{} {}", payload(event, "message"), payload(event, "detail")))
        .collect()
}
const NONE: [String; 0] = [];

// 15: a foreground subagent, run to its end

const FG_CALL: &str = "call-178a2a0c-2c5e-49a6-8fb8-e0fee73d6c1e-0";
const FG_CHILD_CALL: &str = "call-bc7ab91e-2c90-4a0b-b578-8ba7dc84ce7e-0";

/// 15 foreground: the call starts the agent, subagent_finished ends it once with its clean output
#[test]
fn foreground_15_starts_and_ends_once() {
    let run = drive("15-subagent-foreground.ndjson");
    assert_eq!(unmapped(&run), NONE);
    let rows = task_rows(&run.events, FG_CALL);
    let started = rows[0];
    assert_eq!(started["type"], "task.started");
    assert_eq!(payload(started, "taskType"), "subagent");
    assert_eq!(payload(started, "toolUseId"), FG_CALL);
    assert_eq!(payload(started, "title"), "echo check");
    assert_eq!(payload(started, "role"), "general-purpose");
    let starts = only(rows.iter().copied(), "task.started");
    assert_eq!(payload(starts[0], "prompt"), "Run the shell command `echo sub-ok` and reply with its output only.");
    assert_eq!(started["turnId"], "turn-1");

    let ends = only(rows.iter().copied(), "task.completed");
    assert_eq!(ends.len(), 1, "subagent_finished ends it; the SubagentCompleted answer after it adds nothing");
    assert_eq!(payload(ends[0], "status"), "completed");
    assert_eq!(payload(ends[0], "summary"), "sub-ok", "the run's own output, never the call's <subagent_meta> blocks");
    assert_eq!(*payload(ends[0], "usage"), json!({ "totalTokens": 12_011, "toolUses": 1, "durationMs": 3731 }));
    assert_eq!(payload(ends[0], "livenessTtlMs"), 3_600_000);
    let updated = only(rows.iter().copied(), "task.updated");
    assert!(updated.is_empty(), "a run that finished in the foreground was never sent to the background: {updated:?}");

    let progress = only(rows.iter().copied(), "task.progress");
    assert!(!progress.is_empty(), "subagent_progress is the agent's heartbeat");
    assert_eq!(*payload(progress[0], "usage"), json!({ "totalTokens": 11_925, "toolUses": 1, "durationMs": 2102 }));
    assert!(payload(progress[0], "status").is_null(), "a heartbeat names no status: a late one can never reopen an ended run");
    assert_eq!(payload(progress[0], "livenessTtlMs"), 3_600_000, "…and re-arms its hour");
}

/// 15 foreground: the child session's frames are the agent's own rows, on the parent turn
#[test]
fn foreground_15_the_child_sessions_frames_are_the_agents() {
    let run = drive("15-subagent-foreground.ndjson");
    let child = call_rows(&run.events, FG_CHILD_CALL);
    assert!(child.len() >= 2, "the child's run_terminal_command is surfaced");
    for row in &child {
        assert_eq!(row["agentId"], FG_CALL, "owned by the agent, on the envelope…");
        assert_eq!(payload(row, "agentId"), FG_CALL, "…and on the payload");
        assert_eq!(row["turnId"], "turn-1", "riding the parent turn live when it started");
    }
    assert_eq!(child.last().unwrap()["type"], "item.completed");

    assert_eq!(text_of(&run.events, Some(FG_CALL), None), "sub-ok", "the child's words are the agent's");
    let parent_text = text_of(&run.events, None, None);
    assert!(parent_text.ends_with("DONE"), "the parent's own answer: {parent_text}");
    assert!(!parent_text.contains("sub-ok"), "…and never the child's words in the parent's bubble");
    let deltas = only(&run.events, "content.delta");
    let child_reasoning: Vec<_> =
        deltas.into_iter().filter(|event| payload(event, "streamKind") == "reasoning_text" && event["agentId"] == FG_CALL).collect();
    assert!(!child_reasoning.is_empty(), "the child's thinking is the agent's reasoning");
    assert!(child_reasoning.iter().all(|event| event["itemId"].is_string()), "every owned block names its item, so a turnless one can be closed");
    let completed = only(&run.events, "item.completed");
    let child_segments = completed.iter().filter(|event| event["agentId"] == FG_CALL && payload(event, "itemType") != "command_execution").count();
    assert!(child_segments > 0, "the child's own turn end closes its segments");
}

/// The `_meta.totalTokens` a capture's frames carry, split by session: the parent's, and those only a child's.
fn context_sizes(file: &str, parent_session_id: &str) -> (HashSet<i64>, HashSet<i64>) {
    let (mut parent, mut child) = (HashSet::new(), HashSet::new());
    for frame in agent_frames(&read_capture(file)) {
        let params = frame.params.unwrap_or_default();
        let size = params["_meta"]["totalTokens"].as_i64().filter(|size| *size > 0);
        let (Some("session/update"), Some(size)) = (frame.method.as_deref(), size) else { continue };
        (if params["sessionId"] == parent_session_id { &mut parent } else { &mut child }).insert(size);
    }
    let child_only = child.difference(&parent).copied().collect();
    (parent, child_only)
}

/// 15 foreground: the child's context size never moves the parent's meter
#[test]
fn foreground_15_the_childs_context_size_never_moves_the_meter() {
    let run = drive_with("15-subagent-foreground.ndjson", DriveCaptureOptions { context_window: Some(500_000), at_note: None });
    let updates = only(&run.events, "thread.token-usage.updated");
    let sizes: Vec<i64> = updates.into_iter().map(|event| payload(event, "usage")["usedTokens"].as_i64().unwrap()).collect();
    let (parent, child_only) = context_sizes("15-subagent-foreground.ndjson", &run.session_id);
    assert!(!child_only.is_empty(), "the child streams context sizes of its own");
    assert!(!sizes.iter().any(|size| child_only.contains(size)), "a child's _meta.totalTokens reached the meter: {sizes:?}");
    assert!(!sizes.is_empty() && sizes.iter().all(|size| parent.contains(size)), "the meter reads the parent alone");
}

// 16: a background subagent, polled while it ran and after its end

const BG_CALL: &str = "call-a00d2553-adc5-48f4-9181-4a66616fc94f-0";
const BG_CHILD_SHELL: &str = "call-88e87ad3-152e-4eab-b522-89fc544e8db5-0";

/// 16 background: a running poll re-arms, subagent_finished ends it, the late poll adds nothing
#[test]
fn background_16_a_poll_rearms_and_the_late_one_adds_nothing() {
    let run = drive("16-subagent-background-poll.ndjson");
    assert_eq!(unmapped(&run), NONE);
    let rows = task_rows(&run.events, BG_CALL);
    assert_eq!(rows[0]["type"], "task.started");
    assert_eq!(payload(rows[0], "isBackgrounded"), true);
    let starts = only(rows.iter().copied(), "task.started");
    assert_eq!(payload(starts[0], "prompt"), "Run the shell command `sleep 20 && echo bg-done` and reply with its output only.");
    let ends = only(rows.iter().copied(), "task.completed");
    assert_eq!(ends.len(), 1, "once: the poll after the end is no second end");
    assert_eq!(payload(ends[0], "status"), "completed");
    assert_eq!(payload(ends[0], "summary"), "bg-done");
    assert_eq!(ends[0]["turnId"], "turn-1", "an end after its turn names the turn it ran in");
    let progress = only(rows.iter().copied(), "task.progress");
    assert!(progress.iter().any(|row| payload(row, "status") == "running"), "the running poll answer re-arms it");
}

/// 16 background: the child's own auto-backgrounded shell is the agent's, and ends by task_completed
#[test]
fn background_16_the_childs_own_shell_is_the_agents() {
    let run = drive("16-subagent-background-poll.ndjson");
    let shell = task_rows(&run.events, BG_CHILD_SHELL);
    let types: Vec<&str> = shell.iter().map(|row| type_of(row)).collect();
    assert_eq!(types, ["task.started", "task.completed"], "one start, one end; the completed listing after task_completed adds nothing");
    for row in &shell {
        assert_eq!(payload(row, "agentId"), BG_CALL, "owned by the subagent whose session started it");
        assert_eq!(payload(row, "taskType"), "shell");
        assert!(payload(row, "prompt").is_null());
    }
    assert_eq!(payload(shell[1], "status"), "completed");
    assert_eq!(payload(shell[1], "summary"), "bg-done");
    assert_eq!(payload(shell[1], "exitCode"), 0);
}

// 17: resume_from relaunches a finished subagent

const FIRST_CALL: &str = "call-22f4fca9-389a-4943-a3bc-f130066bc4ce-0";
const RESUME_CALL: &str = "call-51239e69-2c1c-4685-bcea-efcad1d1ad5b-1";
const RESUMED_CHILD_CALL: &str = "call-173a5fa4-9b39-4c56-afe0-1cccd99c86b7-1";

/// 17 resume_from: the same roster task runs again under the new call and the new subagent id
#[test]
fn resume_from_17_runs_the_same_task_again() {
    let run = drive("17-subagent-resume-from.ndjson");
    assert_eq!(unmapped(&run), NONE);
    let rows = task_rows(&run.events, FIRST_CALL);
    let starts = only(rows.iter().copied(), "task.started");
    let launches: Vec<&Value> = starts.iter().map(|row| payload(row, "toolUseId")).collect();
    assert_eq!(launches, [FIRST_CALL, RESUME_CALL], "the relaunch contract: a NEW launch id reopens the row");
    let prompts: Vec<&Value> = starts.iter().map(|row| payload(row, "prompt")).collect();
    assert_eq!(
        prompts,
        [
            "Run the shell command `echo first-run` and reply with its output only.",
            "Now run the shell command `echo resumed-ok` and reply with its output only.",
        ]
    );
    let ends = only(rows.iter().copied(), "task.completed");
    let ends: Vec<Value> = ends.iter().map(|row| json!([payload(row, "status"), payload(row, "summary"), payload(row, "toolUseId")])).collect();
    assert_eq!(
        ends,
        [json!(["completed", "first-run", FIRST_CALL]), json!(["completed", "resumed-ok", RESUME_CALL])],
        "the resumed run's own end, found through the new id's resumed_from"
    );
    assert!(task_rows(&run.events, RESUME_CALL).is_empty(), "the resume call is never an agent of its own");
    for row in call_rows(&run.events, RESUMED_CHILD_CALL) {
        assert_eq!(row["agentId"], FIRST_CALL, "the resumed child session's rows are the same agent's");
    }
}

// 18: kill_command_or_subagent, of a subagent and of a shell

const KILLED_AGENT: &str = "call-e64257f2-037e-4f00-95c4-f512daeb136b-1";
const KILLED_SHELL: &str = "01a0d911-4089-7b73-a6b2-4490a4cfe87a";

/// 18 kill: the captured KillTask answer ends the agent stopped, once — subagent_finished adds nothing
#[test]
fn kill_18_ends_the_agent_once() {
    let run = drive("18-subagent-kill.ndjson");
    assert_eq!(unmapped(&run), NONE);
    assert_eq!(ends_and_starts(&run.events, KILLED_AGENT), [json!(["task.started", null]), json!(["task.completed", "stopped"])]);
}

/// 18 kill: a killed shell ends once, by task_completed — the kill answer and the failed listing add nothing
#[test]
fn kill_18_ends_the_shell_once() {
    let run = drive("18-subagent-kill.ndjson");
    assert_eq!(ends_and_starts(&run.events, KILLED_SHELL), [json!(["task.started", null]), json!(["task.completed", "stopped"])]);
}

// 19: a background subagent nobody polls

const UNPOLLED: &str = "call-b929f166-b896-45fa-bdb5-4b7129d05044-0";

/// 19 unpolled: subagent_finished alone ends the run, and the CLI wakes the parent
#[test]
fn unpolled_19_ends_the_run_and_wakes_the_parent() {
    let run = drive("19-subagent-background-unpolled.ndjson");
    assert_eq!(unmapped(&run), NONE);
    let ends = only(task_rows(&run.events, UNPOLLED), "task.completed");
    let ends: Vec<Value> = ends.iter().map(|row| json!([payload(row, "status"), payload(row, "summary")])).collect();
    assert_eq!(ends, [json!(["completed", "e-done"])]);
    assert_eq!(run.turns, ["turn-1", "wake-1"]);
    assert!(text_of(&run.events, None, Some("wake-1")).contains("e-done"));
}

// 20: a monitor

const MONITOR_CALL: &str = "call-a10c31e1-4cd0-406b-baff-e31166971d6d-0";
const MONITOR: &str = "01a0d913-6204-7391-8dbb-5ea888f73f03";

/// 20 monitor: one monitor task, its events as progress, its end by task_completed
#[test]
fn monitor_20_is_one_task() {
    let run = drive("20-monitor.ndjson");
    assert_eq!(unmapped(&run), NONE);
    let rows = task_rows(&run.events, MONITOR);
    let started = only(rows.iter().copied(), "task.started");
    assert_eq!(started.len(), 1, "task_backgrounded, the snapshot and the Monitor answer are one start");
    assert_eq!(payload(started[0], "taskType"), "monitor");
    assert!(payload(started[0], "prompt").is_null());
    assert_eq!(payload(started[0], "title"), "tick watch");
    assert_eq!(payload(started[0], "toolUseId"), MONITOR_CALL);
    let progress = only(rows.iter().copied(), "task.progress");
    let summaries = |status: Value| -> Vec<&Value> {
        progress.iter().filter(|row| *payload(row, "status") == status).map(|row| payload(row, "summary")).collect()
    };
    assert_eq!(summaries(json!("running")), ["tick 1", "tick 2"], "each monitor_event is the monitor's latest line");
    assert_eq!(
        summaries(Value::Null),
        ["tick 1", "tick 2"],
        "each line's wake re-arms the monitor as it opens, status-less, keeping its latest line"
    );
    let ends = only(rows.iter().copied(), "task.completed");
    let ends: Vec<Value> = ends.iter().map(|row| json!([payload(row, "status"), payload(row, "exitCode"), payload(row, "summary")])).collect();
    assert_eq!(
        ends,
        [json!(["completed", 0, "tick 2"])],
        "the completed listing after task_completed adds nothing; a monitor's end shows its LAST line"
    );
    assert_eq!(run.turns, ["turn-1", "wake-1", "wake-2", "wake-3"], "two events and the end woke it");
}

// 22: a foreground subagent past its await budget

const BUDGET_CALL: &str = "call-058f81b9-857c-4320-84f2-eefa4e2b3d6c-0";

/// 22 await budget: the Text answer sends the run to the background, once; subagent_finished ends it
#[test]
fn await_budget_22_sends_the_run_to_the_background_once() {
    let run = drive("22-subagent-await-budget.ndjson");
    assert_eq!(unmapped(&run), NONE);
    let rows: Vec<_> = task_rows(&run.events, BUDGET_CALL).into_iter().filter(|row| row["type"] != "task.progress").collect();
    let shown: Vec<Value> = rows.iter().map(|row| json!([row["type"], payload(row, "isBackgrounded")])).collect();
    assert_eq!(shown, [json!(["task.started", false]), json!(["task.updated", true]), json!(["task.completed", null])]);
    assert_eq!(payload(rows[2], "summary"), "late-ok");
}

// 23: a turn-scoped Stop that cuts a foreground subagent

const CUT_CALL: &str = "call-051e75a0-fd17-4ac0-b9cd-a9d831db32a0-0";

/// The capture with its Stop played where the harness sent it.
fn drive_the_cut() -> Run {
    let at_note = Rc::new(|note: &str, control: &dyn super::testing::capture_driver::DriverControl| {
        if note.contains("sending session/cancel mid-turn") { control.interrupt() } else { Vec::new() }
    });
    drive_with("23-stop-cuts-foreground-subagent.ndjson", DriveCaptureOptions { at_note: Some(at_note), context_window: None })
}

/// 23 cut: session/cancel cancels the foreground child — never sent to the background, ended stopped
#[test]
fn cut_23_cancels_the_foreground_child() {
    let run = drive_the_cut();
    assert_eq!(unmapped(&run), NONE);
    assert_eq!(
        ends_and_starts(&run.events, CUT_CALL),
        [json!(["task.started", null]), json!(["task.completed", "stopped"])],
        "no task.updated {{isBackgrounded}}: the CLI cancels a cut foreground child (subagent_finished cancelled)"
    );
}

/// 23 cut: the Stop closes the spawn call it cut — the CLI never answers it after session/cancel
#[test]
fn cut_23_closes_the_spawn_call() {
    let run = drive_the_cut();
    let rows = call_rows(&run.events, CUT_CALL);
    let closed = only(rows.iter().copied(), "item.completed");
    assert_eq!(closed.len(), 1, "closed once");
    assert_eq!(json!([closed[0]["turnId"], payload(closed[0], "status"), payload(closed[0], "detail")]), json!(["turn-1", "failed", "Stopped."]));
    let turn_end = run.events.iter().position(|event| event["type"] == "turn.completed" && event["turnId"] == "turn-1").unwrap();
    let closed_at = run.events.iter().position(|event| std::ptr::eq(event, closed[0])).unwrap();
    assert!(closed_at < turn_end, "on the turn it cut, before that turn settles");
    assert!(std::ptr::eq(*rows.last().unwrap(), closed[0]), "and nothing of the call after it");
}
