//! Port of apps/daemon/src/agent-host/adapters/claude/workflow.test.ts
//!
//! Claude `Workflow` runs: the coordinator, its member rows and its agents' transcripts, against captures of CLI 2.1.285 (fixtures 17–19;
//! provenance in test/fixtures/claude/README.md).
use super::{ProjectHistoryDeps, project_claude_history};
use claude_sdk::SDKMessage;
use orq_adapter_claude_2::agent_host::adapters::claude::workflow::{
    WorkflowAgentEntry, parse_workflow_launch, parse_workflow_progress, workflow_agent_prompt_of, workflow_agent_status,
};
use orq_adapter_claude_2::agent_host::adapters::claude::workflow_history::{
    ReadWorkflowHistoryRunInput, WorkflowHistoryRun, WorkflowHistoryStatus, WorkflowLaunchCall, WorkflowLaunchText, read_workflow_history_run,
    workflow_launches_in,
};
use orq_adapter_claude_3::agent_host::adapters::claude::fixtures::{
    CLAUDE_FIXTURES_DIR, FixtureLineKind, counting_ids, fixed_clock, read_claude_fixture, replay_claude_fixture,
};
use orq_adapter_claude_3::agent_host::adapters::claude::normalize::{ClaudeNormalizer, ClaudeTurnStart, NormalizerOptions};
use orq_agent_host_support_1::agent_host::support::tail_file::{FileTailOptions, JsonlFileTail, JsonlFileTailRead};
use orq_api_agent_chat_13::api_pkg::agent_chat::{ProviderThreadTurnSnapshot, RuntimeEvent, RuntimeTaskStatus, TaskWorkflowPhase, ThreadSnapshot};
use rt::testing::temp_dir;
use rt::{fs, json, path};
use serde_json::{Value, json};

/// Each event as JSON.
fn values(events: &[RuntimeEvent]) -> Vec<Value> {
    events.iter().map(json::to_value).collect()
}

fn task_id(event: &Value) -> &str {
    event["payload"]["taskId"].as_str().unwrap_or_default()
}

/// The `task.*` rows, of one task when named.
fn task_rows<'a>(events: &'a [Value], id: Option<&str>) -> Vec<&'a Value> {
    let of_task = |event: &&Value| event["type"].as_str().unwrap().starts_with("task.") && id.is_none_or(|id| task_id(event) == id);
    events.iter().filter(of_task).collect()
}

fn of_type<'a>(events: &[&'a Value], kind: &str) -> Vec<&'a Value> {
    events.iter().copied().filter(|event| event["type"] == kind).collect()
}

fn row_summary(event: &Value) -> String {
    let status = event["payload"]["status"].as_str().map(|status| format!(" {status}")).unwrap_or_default();
    format!("{} {}{status}", event["type"].as_str().unwrap(), task_id(event))
}

fn tail(path: &str) -> std::rc::Rc<JsonlFileTail> {
    JsonlFileTail::new(FileTailOptions { path: path.to_owned(), ..Default::default() })
}

fn phases() -> [TaskWorkflowPhase; 2] {
    [TaskWorkflowPhase { index: 1, title: "Gather".to_owned(), origin: rt::Origin::new() }, TaskWorkflowPhase { index: 2, title: "Combine".to_owned(), origin: rt::Origin::new() }]
}

// workflow_progress parsing

/// "dedupes slots and drops unsafe agent ids"
#[test]
fn dedupes_slots_and_drops_unsafe_ids() {
    let snapshot = parse_workflow_progress(&json!({
        "workflow_progress": [
            { "type": "workflow_agent", "index": 1, "label": "old", "state": "start" },
            { "type": "workflow_agent", "index": 1, "label": "gather:alpha", "state": "progress", "agentId": "aebd584875df53fac", "attempt": 2 },
            { "type": "workflow_agent", "index": 2, "label": "evil", "state": "start", "agentId": "../../etc/passwd" },
            { "type": "workflow_agent", "label": "no index", "state": "done" }
        ]
    }))
    .expect("a snapshot");
    let agents: Vec<_> = snapshot.agents.iter().map(|agent| (agent.index, agent.label.as_str(), agent.agent_id.as_deref())).collect();
    assert_eq!(agents, [(1, "gather:alpha", Some("aebd584875df53fac")), (2, "evil", None)]);
}

/// "maps failed and skipped agents to distinct shared states"
#[test]
fn maps_failed_and_skipped_agents() {
    let status = |skipped| {
        workflow_agent_status(&WorkflowAgentEntry { index: 1, label: "a".to_owned(), state: "error".to_owned(), skipped, ..Default::default() })
    };
    assert_eq!(status(None), RuntimeTaskStatus::Failed);
    assert_eq!(status(Some(true)), RuntimeTaskStatus::Cancelled);
}

/// "rejects malformed launches and unsafe session URLs"
#[test]
fn rejects_malformed_launches() {
    let parse = |result: Value| parse_workflow_launch(result.as_object());
    let launch = parse(json!({
        "status": "async_launched",
        "taskId": "wvg2ao9ra",
        "runId": "wf_68d12d28-357",
        "transcriptDir": "/x/subagents/workflows/wf_68d12d28-357",
        "scriptPath": "/x/workflows/scripts/capture-demo-wf_68d12d28-357.js",
        "sessionUrl": "javascript:alert(1)"
    }))
    .expect("a launch");
    assert_eq!(launch.task_id, "wvg2ao9ra");
    assert_eq!(launch.run_handles.session_url, None);
    assert_eq!(parse(json!({ "status": "async_launched" })), None);
}

/// "unwraps an agent's computed task from its transcript's first record"
#[test]
fn unwraps_an_agents_computed_task() {
    let content = "[Workflow harness — computed task] The task text below was computed at runtime. The computed task text follows:\n  Line one\n    indented\n  Line three";
    let record = json!({ "type": "user", "message": { "role": "user", "content": content } });
    assert_eq!(workflow_agent_prompt_of(&record).as_deref(), Some("Line one\n  indented\nLine three"));
    assert_eq!(workflow_agent_prompt_of(&json!({ "type": "user", "message": { "content": "plain" } })), None);
}

// Fixture 17: a completed two-phase workflow

/// "puts the run's handles and phases on the coordinator"
#[test]
fn puts_handles_and_phases_on_the_coordinator() {
    let events = values(&replay_claude_fixture("17-workflow.ndjson").events);
    let coordinator = task_rows(&events, Some("wvg2ao9ra"));
    let started = &of_type(&coordinator, "task.started")[0]["payload"];
    assert_eq!(started["taskType"], "local_workflow");
    assert_eq!(started["workflowName"], "capture-demo");
    assert!(started["prompt"].as_str().unwrap().starts_with("export const meta"));
    let updated = &of_type(&coordinator, "task.updated")[0]["payload"]["runHandles"];
    assert_eq!(updated["runId"], "wf_68d12d28-357");
    assert!(updated["transcriptDir"].as_str().unwrap().ends_with("subagents/workflows/wf_68d12d28-357"));
    let progress = of_type(&coordinator, "task.progress");
    assert_eq!(progress[0]["payload"]["phases"], json::to_value(&phases()));
    // The frame's `last_tool_name` is a member's label, never a tool.
    for row in progress {
        assert!(row["payload"].get("lastToolName").is_none());
        let summary = row["payload"]["summary"].as_str().unwrap();
        assert!(summary.starts_with("Gather: ") || summary.starts_with("Combine: "), "{summary}");
    }
}

/// "gives every agent slot its own member rows, in order, before the run ends"
#[test]
fn gives_every_slot_its_member_rows() {
    let events = values(&replay_claude_fixture("17-workflow.ndjson").events);
    let members: Vec<_> = task_rows(&events, None).into_iter().filter(|event| task_id(event).contains(":wf:")).collect();
    let ids = ["wvg2ao9ra:wf:1", "wvg2ao9ra:wf:2", "wvg2ao9ra:wf:3"];
    let ends: Vec<_> = of_type(&members, "task.completed").iter().map(|event| row_summary(event)).collect();
    assert_eq!(ends, ids.map(|id| format!("task.completed {id} completed")));
    let starts = of_type(&members, "task.started");
    assert_eq!(starts.iter().map(|event| task_id(event)).collect::<Vec<_>>(), ids);
    for row in &starts {
        assert_eq!(row["payload"]["parentAgentId"], "wvg2ao9ra");
        assert_eq!(row["payload"]["taskType"], "workflow_agent");
    }
    let combine = &starts[2]["payload"];
    assert_eq!(combine["phaseIndex"], 2);
    assert_eq!(combine["phaseTitle"], "Combine");
    let last_member = events.iter().rposition(|event| event == *members.last().unwrap()).unwrap();
    let run_end = events.iter().position(|event| event["type"] == "task.completed" && task_id(event) == "wvg2ao9ra").unwrap();
    assert!(last_member < run_end);
}

// Fixture 18: a workflow stopped mid-run

/// "stops every open member ahead of the coordinator"
#[test]
fn stops_every_member_before_the_coordinator() {
    let events = values(&replay_claude_fixture("18-workflow-stop.ndjson").events);
    let ends: Vec<_> =
        events.iter().filter(|event| event["type"] == "task.completed" || event["type"] == "task.updated").map(row_summary).collect();
    assert_eq!(
        ends[ends.len() - 4..],
        [
            "task.completed w63c5max6:wf:1 stopped",
            "task.completed w63c5max6:wf:2 stopped",
            "task.updated w63c5max6 cancelled",
            "task.completed w63c5max6 stopped"
        ]
    );
}

// Fixture 19: a workflow agent's transcript

/// "projects the captured agent's tool call, result and answer into its drill-in once"
#[rt::test]
async fn projects_an_agents_transcript_once() {
    let normalizer = replay_claude_fixture("19-workflow-tools.ndjson").normalizer;
    let transcript = path::join(&[
        CLAUDE_FIXTURES_DIR,
        "19-workflow-tools.disk",
        "73710e20-3349-4b51-8911-683bd829bcff",
        "subagents",
        "workflows",
        "wf_fdfa9e63-30d",
        "agent-a804d5a6192e9aab8.jsonl",
    ]);
    let read = tail(&transcript).read().await;
    let member_task_id = "wokihcb1u:wf:1";
    let events = values(&normalizer.workflow_agent_records(member_task_id, &read.records));
    assert!(events.iter().all(|event| event["agentId"] == member_task_id));
    let call = events
        .iter()
        .find(|event| event["type"] == "item.started" && event["payload"]["itemType"] != "assistant_message")
        .expect("the call's start");
    assert_eq!(call["payload"]["data"]["toolName"], "Read");
    let completed = events.iter().find(|event| event["type"] == "item.completed" && event["itemId"] == call["itemId"]).expect("its end");
    assert_eq!(completed["payload"]["status"], "completed");
    let text = events
        .iter()
        .find(|event| event["type"] == "content.delta" && event["payload"]["streamKind"] == "assistant_text")
        .expect("the agent's text");
    assert_eq!(text["payload"]["delta"], "alpha");

    // A re-read (a replaced file, a drain after a poll) repeats nothing.
    assert_eq!(normalizer.workflow_agent_records(member_task_id, &read.records), []);
    // An unknown member is not guessed at.
    assert_eq!(normalizer.workflow_agent_records("wokihcb1u:wf:9", &read.records), []);
}

// JsonlFileTail

/// "waits for a file and for a line's newline, and survives a replaced file"
#[rt::test]
async fn tail_waits_for_a_file_and_a_newline() {
    let dir = temp_dir("jsonl-tail-");
    let path = dir.join("agent-a.jsonl");
    let tail = tail(&path);
    assert_eq!(tail.read().await, JsonlFileTailRead { records: Vec::new(), done: false });

    fs::write_file(&path, "{\"n\":1}\n{\"n\":").await.unwrap();
    assert_eq!(tail.read().await.records, [json!({ "n": 1 })]);
    fs::append_file(&path, "2}\nnot json\n{\"n\":3}\n").await.unwrap();
    assert_eq!(tail.read().await.records, [json!({ "n": 2 }), json!({ "n": 3 })]);

    fs::write_file(&path, "{\"n\":9}\n").await.unwrap();
    assert_eq!(tail.read().await.records, [json!({ "n": 9 })]);
}

// A resumed session's workflow runs

fn projects_dir(fixture: &str) -> String {
    path::join(&[CLAUDE_FIXTURES_DIR, &format!("{fixture}.disk")])
}

/// The only launch in a capture.
fn launch_text(fixture: &str) -> WorkflowLaunchCall {
    let lines = read_claude_fixture(fixture);
    let messages = lines.iter().filter(|line| line.kind == FixtureLineKind::SdkMessage).filter_map(|line| line.data.get("message"));
    let mut launches = workflow_launches_in(messages);
    assert_eq!(launches.len(), 1);
    launches.remove(0)
}

/// The run of a capture's only launch, read from what the capture left on disk.
async fn read_run(fixture: &str, session_id: &str) -> WorkflowHistoryRun {
    let WorkflowLaunchCall { tool_use_id, launch } = launch_text(&format!("{fixture}.ndjson"));
    let projects_dir = projects_dir(fixture);
    let session_dir = path::join(&[&projects_dir, session_id]);
    read_workflow_history_run(ReadWorkflowHistoryRunInput { projects_dir, session_dir, tool_use_id, launch }).await
}

/// "finds each launch by its call and its result text"
#[test]
fn finds_each_launch() {
    let WorkflowLaunchCall { tool_use_id, launch } = launch_text("17-workflow.ndjson");
    assert_eq!(tool_use_id, "toolu_01DvgoeJ76Kfa7KTjUtk9jrY");
    let expected = WorkflowLaunchText {
        task_id: "wvg2ao9ra".to_owned(),
        run_id: "wf_68d12d28-357".to_owned(),
        summary: Some("Two-phase capture demo".to_owned()),
    };
    assert_eq!(launch, expected);
    let unsafe_run = "Workflow launched in background. Task ID: x\nRun ID: ../x";
    let messages = [
        json!({ "content": [{ "type": "tool_use", "id": "toolu_x", "name": "Workflow" }] }),
        json!({ "content": [{ "type": "tool_result", "tool_use_id": "toolu_x", "content": unsafe_run }] }),
    ];
    assert_eq!(workflow_launches_in(&messages), []);
}

/// "falls back to the journal when the run left no snapshot"
#[rt::test]
async fn falls_back_to_the_journal() {
    let run = read_run("17-workflow", "97167e25-8c30-431f-b9f7-1cc1b48bd80b").await;
    assert_eq!(run.status, WorkflowHistoryStatus::Stopped);
    assert_eq!(run.phases, phases());
    let agents: Vec<_> = run.agents.iter().map(|agent| (agent.index, agent.label.as_str(), agent.status, agent.result.as_deref())).collect();
    let completed = RuntimeTaskStatus::Completed;
    assert_eq!(
        agents,
        [
            (1, "gather:alpha", completed, Some("alpha")),
            (2, "gather:beta", completed, Some("beta")),
            (3, "combine", completed, Some("alpha beta done"))
        ]
    );
}

/// "projects the run's roster and each agent's conversation, owned by its member"
#[rt::test]
async fn projects_the_roster_and_conversations() {
    let run = read_run("19-workflow-tools", "73710e20-3349-4b51-8911-683bd829bcff").await;
    let tool_use_id = run.tool_use_id.clone();
    let items = vec![
        json!({ "type": "user", "uuid": "u1", "message": { "role": "user", "content": "run it" } }),
        json!({
            "type": "assistant",
            "uuid": "a1",
            "message": { "role": "assistant", "content": [{ "type": "tool_use", "id": tool_use_id, "name": "Workflow", "input": {} }] }
        }),
        json::to_value(&run),
    ];
    let turns = vec![ProviderThreadTurnSnapshot { id: "turn-1".to_owned(), items }];
    let deps = ProjectHistoryDeps { clock: fixed_clock(Some("1970-01-01T00:00:00.000Z")), ids: counting_ids() };
    let events = values(&project_claude_history(&ThreadSnapshot { thread_id: "thread-history".to_owned(), turns }, &deps));
    let summaries: Vec<_> = task_rows(&events, None).into_iter().map(row_summary).collect();
    assert_eq!(
        summaries,
        [
            "task.started wokihcb1u",
            "task.started wokihcb1u:wf:1",
            "task.completed wokihcb1u:wf:1 completed",
            "task.completed wokihcb1u completed"
        ]
    );
    let coordinator = &task_rows(&events, Some("wokihcb1u"))[0]["payload"];
    assert_eq!(coordinator["taskType"], "local_workflow");
    assert_eq!(coordinator["toolUseId"], tool_use_id);
    let owned: Vec<_> = events.iter().filter(|event| event["agentId"] == "wokihcb1u:wf:1" && event["type"] == "item.completed").collect();
    let item_types: Vec<_> = owned.iter().map(|event| event["payload"]["itemType"].as_str().unwrap()).collect();
    assert_eq!(item_types, ["dynamic_tool_call", "assistant_message"]);
    assert_eq!(owned[0]["payload"]["data"]["toolName"], "Read");
    let end = events.iter().find(|event| event["type"] == "turn.completed").expect("the turn's end");
    assert_eq!(end["payload"]["tokenUsage"]["hasSubagents"], true);
}

// A Workflow result that beats its run's start edge

/// "keeps the run handles for the coordinator's start row"
#[test]
fn keeps_the_run_handles_of_an_early_result() {
    let mut lines = read_claude_fixture("17-workflow.ndjson");
    let is_message = |kind: FixtureLineKind| kind == FixtureLineKind::SdkMessage;
    let start = lines.iter().position(|line| is_message(line.kind) && line.data["subtype"] == "task_started").expect("the run's start");
    let is_launch_result = |data: &Value| json::stringify(data).contains(r#""tool_use_result":{"status":"async_launched""#);
    let result = lines.iter().position(|line| is_message(line.kind) && is_launch_result(&line.data)).expect("the launch's result");
    assert!(result > start);
    let result_line = lines.remove(result);
    lines.insert(start, result_line);

    let normalizer = ClaudeNormalizer::new(NormalizerOptions::new("t", fixed_clock(None), counting_ids()));
    let mut events = Vec::new();
    for line in lines {
        match line.kind {
            FixtureLineKind::Input => {
                let turn_id = json::string(&line.data["uuid"]);
                events.extend(normalizer.begin_turn(ClaudeTurnStart { anchor_uuid: Some(turn_id.clone()), turn_id, ..Default::default() }));
            }
            FixtureLineKind::SdkMessage => events.extend(normalizer.handle_message(&SDKMessage::new(line.data))),
            _ => {}
        }
    }
    let events = values(&events);
    let started = &of_type(&task_rows(&events, Some("wvg2ao9ra")), "task.started")[0]["payload"];
    assert_eq!(started["runHandles"]["runId"], "wf_68d12d28-357");
    assert_eq!(started["taskType"], "local_workflow");
}

// Workflow review regressions

/// "a snapshot after the run ended reopens nothing"
#[test]
fn a_late_snapshot_reopens_nothing() {
    let normalizer = replay_claude_fixture("18-workflow-stop.ndjson").normalizer;
    let late = normalizer.handle_message(&SDKMessage::new(json!({
        "type": "system",
        "subtype": "task_progress",
        "task_id": "w63c5max6",
        "description": "Slow: slow:1",
        "usage": { "total_tokens": 1, "tool_uses": 0, "duration_ms": 1 },
        "workflow_progress": [
            { "type": "workflow_phase", "index": 1, "title": "Slow" },
            {
                "type": "workflow_agent",
                "index": 1,
                "label": "slow:1",
                "phaseIndex": 1,
                "state": "progress",
                "startedAt": 1,
                "agentId": "a1",
                "tokens": 99
            }
        ],
        "session_id": "s",
        "uuid": "u-progress-{\"tokens\":99}"
    })));
    let late = values(&late);
    assert!(!task_rows(&late, None).iter().any(|event| task_id(event).contains(":wf:")));
}

/// "an agent first seen finished keeps its start row and its prompt beside its end"
#[test]
fn an_agent_first_seen_finished_keeps_its_start_row() {
    let normalizer = ClaudeNormalizer::new(NormalizerOptions::new("t", fixed_clock(None), counting_ids()));
    let events = normalizer.handle_message(&SDKMessage::new(json!({
        "type": "system", "subtype": "task_progress", "task_id": "w1", "description": "Slow: slow:1",
        "usage": { "total_tokens": 1, "tool_uses": 0, "duration_ms": 1 },
        "workflow_progress": [
            { "type": "workflow_phase", "index": 1, "title": "Slow" },
            {
                "type": "workflow_agent", "index": 1, "label": "slow:1", "phaseIndex": 1, "state": "done", "startedAt": 1, "agentId": "a1",
                "promptPreview": "Read alpha"
            }
        ],
        "session_id": "s", "uuid": "u-done"
    })));
    let events = values(&events);
    let rows = task_rows(&events, Some("w1:wf:1"));
    assert_eq!(rows.iter().map(|event| event["type"].as_str().unwrap()).collect::<Vec<_>>(), ["task.started", "task.completed"]);
    assert_eq!(rows[0]["payload"]["prompt"], "Read alpha");
    // The thread keys its rows by event id: one id for both would leave only the end.
    assert_ne!(rows[0]["eventId"], rows[1]["eventId"]);
}

/// "reads in-session history but never follows outside links or journal ids"
#[rt::test]
async fn never_follows_outside_links_or_ids() {
    let temp = temp_dir("wf-history-boundary-");
    let projects_dir = temp.join("projects");
    let session_dir = path::join(&[&projects_dir, "session"]);
    let outside = temp.join("outside");
    let run_dir = path::join(&[&session_dir, "subagents", "workflows", "wf_x"]);
    let snapshot = path::join(&[&session_dir, "workflows", "wf_x.json"]);
    let journal = path::join(&[&run_dir, "journal.jsonl"]);
    let transcript = path::join(&[&run_dir, "agent-a1.jsonl"]);
    let read_in = |session_dir: &str| {
        read_workflow_history_run(ReadWorkflowHistoryRunInput {
            projects_dir: projects_dir.clone(),
            session_dir: session_dir.to_owned(),
            tool_use_id: "toolu_x".to_owned(),
            launch: WorkflowLaunchText { task_id: "wx".to_owned(), run_id: "wf_x".to_owned(), summary: None },
        })
    };
    let read = || read_in(&session_dir);
    let outside_file = |name: &str| path::join(&[&outside, name]);
    let line = |value: Value| format!("{}\n", json::stringify(&value));
    let agent_text = |text: &str| line(json!({ "type": "assistant", "message": { "role": "assistant", "content": [{ "type": "text", "text": text }] } }));

    fs::mkdir(&path::dirname(&snapshot), fs::MkdirOptions::new().recursive(true)).await.unwrap();
    fs::mkdir(&run_dir, fs::MkdirOptions::new().recursive(true)).await.unwrap();
    fs::mkdir(&outside, fs::MkdirOptions::default()).await.unwrap();
    fs::write_file(&snapshot, json::stringify(&json!({ "taskId": "wx", "status": "completed", "workflowName": "inside" }))).await.unwrap();
    assert_eq!(read().await.workflow_name.as_deref(), Some("inside"));

    fs::write_file(&outside_file("snapshot.json"), json::stringify(&json!({ "taskId": "wx", "workflowName": "outside" }))).await.unwrap();
    fs::unlink(&snapshot).await.unwrap();
    fs::symlink(&outside_file("snapshot.json"), &snapshot).await.unwrap();
    assert_eq!(read().await.workflow_name, None);

    let outside_journal = line(json!({ "type": "started", "key": "k", "agentId": "a1", "label": "outside" }));
    fs::write_file(&outside_file("journal.jsonl"), outside_journal).await.unwrap();
    fs::symlink(&outside_file("journal.jsonl"), &journal).await.unwrap();
    assert_eq!(read().await.agents, []);
    fs::unlink(&journal).await.unwrap();

    let evil = line(json!({ "type": "started", "key": "k", "agentId": "../../../../secret", "label": "evil" }));
    let good = line(json!({ "type": "started", "key": "good", "agentId": "a1", "label": "inside" }));
    fs::write_file(&journal, format!("{evil}{good}")).await.unwrap();
    fs::write_file(&transcript, agent_text("inside")).await.unwrap();
    let in_bounds = read().await;
    assert_eq!(in_bounds.agents.iter().map(|agent| agent.label.as_str()).collect::<Vec<_>>(), ["inside"]);
    assert_eq!(in_bounds.agents[0].records.len(), 1);

    fs::write_file(&outside_file("agent.jsonl"), agent_text("outside")).await.unwrap();
    fs::unlink(&transcript).await.unwrap();
    fs::symlink(&outside_file("agent.jsonl"), &transcript).await.unwrap();
    assert_eq!(read().await.agents[0].records, Vec::<Value>::new());

    let linked_session = path::join(&[&projects_dir, "linked-session"]);
    fs::mkdir(&outside_file("workflows"), fs::MkdirOptions::default()).await.unwrap();
    let outside_session = json::stringify(&json!({ "taskId": "wx", "workflowName": "outside-session" }));
    fs::write_file(&path::join(&[&outside, "workflows", "wf_x.json"]), outside_session).await.unwrap();
    fs::symlink(&outside, &linked_session).await.unwrap();
    assert_eq!(read_in(&linked_session).await.workflow_name, None);
}

// JsonlFileTail reads

/// "reads a long line completely across concurrent reads without repeating records"
#[rt::test]
async fn reads_a_long_line_across_reads() {
    let dir = temp_dir("jsonl-tail-long-");
    let path = dir.join("agent-a.jsonl");
    let big = json!({ "big": "x".repeat(600 * 1024) });
    fs::write_file(&path, format!("{}\n{{\"n\":2}}\n", json::stringify(&big))).await.unwrap();
    let tail = tail(&path);
    let reads = rt::promise::all_settled([tail.read(), tail.read()]).await;
    assert_eq!(reads[1].records, reads[0].records);
    let mut records = reads[0].records.clone();
    for _ in 0..4 {
        records.extend(tail.read().await.records);
    }
    assert!(records == [big, json!({ "n": 2 })], "{} records", records.len());
}

/// "refuses a link, however it is named"
#[rt::test]
async fn refuses_a_link() {
    let dir = temp_dir("jsonl-tail-link-");
    let target = dir.join("elsewhere.jsonl");
    fs::write_file(&target, "{\"n\":1}\n").await.unwrap();
    let link = dir.join("agent-a.jsonl");
    fs::symlink(&target, &link).await.unwrap();
    assert_eq!(tail(&link).read().await, JsonlFileTailRead { records: Vec::new(), done: true });
}
