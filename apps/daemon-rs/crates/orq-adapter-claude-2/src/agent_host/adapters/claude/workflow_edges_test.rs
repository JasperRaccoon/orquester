//! The edges `workflow.test.ts` (ported in `orq-adapter-claude-6`) leaves out; the answers are the TS modules'.
use super::super::workflow::*;
use super::*;

#[test]
fn reads_odd_slots_field_by_field() {
    let message = json!({ "workflow_progress": [
        { "type": "workflow_phase", "index": 2, "title": "B" },
        { "type": "workflow_phase", "index": 1, "title": " " },
        { "type": "workflow_phase", "index": 0, "title": "A" },
        {
            "type": "workflow_agent", "index": 3.0, "label": " ", "state": 7, "startedAt": 1.5, "tokens": -1, "attempt": 1.5,
            "skipped": "yes", "blocked": true,
        },
        { "type": "workflow_agent", "index": -1 },
        { "type": "workflow_log", "index": 9 },
        "x",
    ] });
    let phase = |index: i64, title: &str| TaskWorkflowPhase { index, title: title.into(), origin: rt::Origin::new() };
    let agent = WorkflowAgentEntry { index: 3, label: "agent 3".into(), started_at: Some(1.5), blocked: Some(true), ..Default::default() };
    assert_eq!(
        parse_workflow_progress(&message),
        Some(WorkflowProgressSnapshot { phases: vec![phase(0, "A"), phase(2, "B")], agents: vec![agent] })
    );
    assert_eq!(parse_workflow_progress(&json!({})), None);
    assert_eq!(parse_workflow_progress(&json!([])), None);
}

/// A slot past the bound is left out, while one already there still moves.
#[test]
fn bounds_the_slots_but_not_their_updates() {
    let slot = |index: i64, label: &str| json!({ "type": "workflow_agent", "index": index, "label": label });
    let mut rows: Vec<Value> = (0..1001).map(|index| slot(index, "first")).collect();
    rows.push(slot(0, "retried"));
    let agents = parse_workflow_progress(&json!({ "workflow_progress": rows })).unwrap().agents;
    assert_eq!(agents.len(), 1000);
    assert_eq!((agents[0].label.as_str(), agents[999].index), ("retried", 999));
}

#[test]
fn a_fingerprint_and_a_status_are_the_ones_ts_gives() {
    let entry = |state: &str, started_at: Option<f64>| WorkflowAgentEntry {
        index: 1,
        label: "l".into(),
        state: state.into(),
        started_at,
        ..Default::default()
    };
    let running = WorkflowAgentEntry { tokens: Some(3), agent_id: Some("a".into()), ..entry("progress", Some(1.5)) };
    assert_eq!(workflow_agent_fingerprint(&running), r#"["progress",null,"a",1.5,3,null,null,null,null,null,null,"l",null]"#);
    for (slot, status) in [
        (entry("start", None), RuntimeTaskStatus::Pending),
        (entry("start", Some(0.0)), RuntimeTaskStatus::Running),
        (entry("odd", Some(1.0)), RuntimeTaskStatus::Running),
        (entry("error", None), RuntimeTaskStatus::Failed),
    ] {
        assert_eq!(workflow_agent_status(&slot), status, "{slot:?}");
    }
}

#[test]
fn unindents_a_task_by_two_spaces_a_line() {
    let prompt = |content: Value| workflow_agent_prompt_of(&json!({ "type": "user", "message": { "content": content } }));
    let text = "[Workflow harness x]\nThe computed task text follows:\n    a\n b\n\n  c";
    assert_eq!(prompt(json!(text)).as_deref(), Some("  a\n b\n\nc"));
    assert_eq!(prompt(json!([{ "type": "text", "text": "[Workflow harness" }])), None);
    assert_eq!(prompt(json!("hi The computed task text follows:\nx")), None);
}

/// Only a result that follows its own `Workflow` call and did not fail names a run; its text parts are joined as `String()` writes them.
#[test]
fn reads_a_launch_out_of_its_text_parts() {
    let launched = "Workflow launched\nTask ID: t\nRun ID: r";
    let content = json!({ "content": [
        { "type": "tool_result", "tool_use_id": "a", "content": launched },
        { "type": "tool_use", "id": "a", "name": "Workflow" },
        { "type": "tool_use", "id": "b", "name": "Bash" },
        { "type": "tool_result", "tool_use_id": "b", "content": launched },
        { "type": "tool_result", "tool_use_id": "a", "is_error": true, "content": launched },
        { "type": "tool_result", "tool_use_id": "a", "content": [
            { "type": "text", "text": "Workflow launched\n" }, { "type": "text" }, { "type": "text", "text": 7 },
            { "type": "image", "text": "no" }, { "type": "text", "text": " Task ID:\t t1 \r\nRun ID: r1\nSummary:  " },
        ] },
        { "type": "tool_result", "tool_use_id": "a", "content": "Workflow launched\nTask ID: \nRun ID: r" },
    ] });
    let launch = WorkflowLaunchText { task_id: "t1".into(), run_id: "r1".into(), summary: None };
    assert_eq!(workflow_launches_in([&Value::Null, &json!([1]), &content]), [WorkflowLaunchCall { tool_use_id: "a".into(), launch }]);
}

struct Session {
    root: rt::testing::TempDir,
    dir: String,
}
impl Session {
    /// One run `r1` with a journal of retries, an unsafe id and a torn line, and one agent's transcript.
    fn new() -> Self {
        let root = rt::testing::temp_dir("orq-claude-workflow-");
        let run = "projects/p/s/subagents/workflows/r1";
        let journal = [
            json!({ "type": "started", "key": "k1", "agentId": "a1", "label": "one", "phase": "P" }),
            json!({ "type": "started", "key": "k2", "agentId": "a2" }),
            json!({ "type": "failed", "key": "k1", "agentId": "a1" }),
            json!({ "type": "started", "key": "k1", "agentId": "a3" }),
            json!({ "type": "result", "key": "k1", "agentId": "a1", "result": "stale" }),
            json!({ "type": "result", "key": "k1", "agentId": "a3", "result": { "b": 1, "a": [null] } }),
            json!({ "type": "started", "key": "k3", "agentId": "../x", "label": "bad" }),
            json!({ "type": "started", "key": "k4", "agentId": "a4", "phase": "Q" }),
            json!({ "type": "result", "key": "k4", "agentId": "a4", "result": null }),
            json!({ "type": "started", "key": "k5", "agentId": "a5", "phase": "P" }),
            json!({ "type": "result", "key": "k5", "agentId": "a5" }),
        ];
        let lines: String = journal.iter().map(|row| json::stringify(row) + "\n").collect();
        root.write(&format!("{run}/journal.jsonl"), lines + "{torn");
        let transcript = concat!(
            r#"{"type":"system"}"#,
            "\n",
            r#"{"type":"user","message":{"content":"[Workflow harness]\nThe computed task text follows:\n  do it"}}"#,
            "\n\n",
            r#"{"type":"assistant"}"#,
            "\n{torn"
        );
        root.write(&format!("{run}/agent-a3.jsonl"), transcript);
        let dir = root.join("projects/p/s");
        Self { root, dir }
    }
    fn snapshot(&self, snapshot: Value) {
        self.root.write("projects/p/s/workflows/r1.json", json::stringify(&snapshot));
    }
    /// The run as JSON, with this session's directory out of it.
    async fn read(&self) -> String {
        let launch = WorkflowLaunchText { task_id: "t1".into(), run_id: "r1".into(), summary: Some("sum".into()) };
        let input = ReadWorkflowHistoryRunInput {
            projects_dir: self.root.join("projects"),
            session_dir: self.dir.clone(),
            tool_use_id: "tu".into(),
            launch,
        };
        json::stringify(&read_workflow_history_run(input).await).replace(&self.dir, "<session>")
    }
}

const RECORDS: &str = concat!(
    r#"[{"type":"user","message":{"content":"[Workflow harness]\nThe computed task text follows:\n  do it"}},"#,
    r#"{"type":"assistant"}]"#
);

/// A snapshot of another launch is ignored; a retry keeps its slot, label and phase; `null` is a result and an absent one is none.
#[rt::test]
async fn reads_a_run_from_its_journal_as_ts_does() {
    let session = Session::new();
    session.snapshot(json!({ "taskId": "other", "status": "completed", "workflowName": "X" }));
    let expected = [
        r#"{"type":"orquester.workflow_run","taskId":"t1","toolUseId":"tu","description":"sum","#,
        r#""runHandles":{"runId":"r1","transcriptDir":"<session>/subagents/workflows/r1"},"status":"stopped","#,
        r#""phases":[{"index":1,"title":"P"},{"index":2,"title":"Q"}],"agents":["#,
        r#"{"index":1,"label":"one","status":"completed","phaseIndex":1,"phaseTitle":"P","attempt":2,"prompt":"do it","#,
        r#""result":"{\"b\":1,\"a\":[null]}","records":"#,
        RECORDS,
        r#"},{"index":2,"label":"agent 2","status":"interrupted","attempt":1,"records":[]},"#,
        r#"{"index":3,"label":"agent 3","status":"completed","phaseIndex":2,"phaseTitle":"Q","attempt":1,"result":"null","records":[]},"#,
        r#"{"index":4,"label":"agent 4","status":"completed","phaseIndex":1,"phaseTitle":"P","attempt":1,"records":[]}]}"#,
    ];
    assert_eq!(session.read().await, expected.concat());
}

/// Nothing runs after a run that completed, whatever the snapshot's slots say; odd totals are left out.
#[rt::test]
async fn reads_a_run_from_its_snapshot_as_ts_does() {
    let session = Session::new();
    session.snapshot(json!({
        "taskId": "t1", "status": "completed", "workflowName": "X", "summary": " ", "script": "s",
        "totalTokens": 1.5, "totalToolCalls": 4, "durationMs": 0,
        "workflowProgress": [
            { "type": "workflow_phase", "index": 0, "title": "Z" },
            { "type": "workflow_agent", "index": 0, "agentId": "a3", "state": "progress", "promptPreview": "pp" },
            { "type": "workflow_agent", "index": 1, "state": "start", "promptPreview": "pp" },
        ],
    }));
    let expected = [
        r#"{"type":"orquester.workflow_run","taskId":"t1","toolUseId":"tu","workflowName":"X","description":"sum","script":"s","#,
        r#""runHandles":{"runId":"r1","transcriptDir":"<session>/subagents/workflows/r1"},"status":"completed","#,
        r#""phases":[{"index":0,"title":"Z"}],"agents":[{"index":0,"label":"agent 0","status":"completed","prompt":"do it","records":"#,
        RECORDS,
        r#"},{"index":1,"label":"agent 1","status":"completed","prompt":"pp","records":[]}],"toolCalls":4,"durationMs":0}"#,
    ];
    assert_eq!(session.read().await, expected.concat());
}
