use super::*;
use rt::json;

fn read<T: serde::de::DeserializeOwned>(text: &str) -> T {
    json::parse_as(text).unwrap()
}

/// `run.json` and `index.json` are only cast in TS: a field another version wrote differently costs that field, never the run.
#[test]
fn a_run_with_missing_and_odd_fields_still_reads() {
    let run: WorkflowRun = read(
        r#"{
            "id": "r1", "workflowId": "w1", "status": "running", "queuedAt": "t0", "durationMs": "12", "skipReason": "paused", "errorKind": "later",
            "trigger": { "kind": "webhook", "text": "From a hook" }, "tempProject": { "path": "/tmp/p", "deleted": "no" }, "current": 3, "later": 1,
            "definition": { "id": "w1", "name": "W", "project": { "kind": "existing", "projectPath": "/w/p" }, "createdAt": "t", "updatedAt": "t" },
            "triggerPayload": { "kind": "git", "event": "issue", "ref": "refs/heads/main", "sha": "abc", "pr": { "number": 7, "action": "locked" } },
            "blocks": {
                "a": {
                    "nodeId": "a", "type": "agent", "status": "failed", "attempt": 2, "queuedAt": 5, "output": null, "mystery": true,
                    "error": { "kind": "timeout" }, "warnings": "none", "sessionId": "s",
                    "selection": { "chosen": null, "skipped": [{ "agent": "claude" }, 7, { "agent": "codex", "why": "notSeeded" }] },
                    "hops": [{ "agent": "claude", "sessionId": "s", "reason": "bored", "via": "teleported" }],
                    "passes": [{ "pass": 1, "status": "vanished", "report": { "summary": "ok", "outputs": [] } }]
                },
                "b": null
            },
            "takenEdges": ["e1", 2], "startedBy": { "kind": "robot" }, "loopCounters": { "e1": 2, "e2": "x" },
            "gates": { "g": { "gateId": "g", "phase": "agent", "decider": { "kind": "committee", "label": "all" }, "choices": [{ "id": "ok", "color": "teal" }] } }
        }"#,
    );
    assert_eq!((run.id.as_str(), run.status, run.duration_ms, run.skip_reason), ("r1", WorkflowRunStatus::Running, None, None));
    assert_eq!((run.trigger.kind, run.trigger.text.as_deref()), (WorkflowTriggerKind::Manual, Some("From a hook")));
    assert_eq!(run.temp_project, Some(WorkflowRunTempProject { path: "/tmp/p".into(), ..Default::default() }));
    assert_eq!((run.summary.extra.get("later"), run.started_by.as_ref(), run.taken_edges.as_slice()), (Some(&1.into()), None, &["e1".to_owned()][..]));
    assert_eq!(run.loop_counters, Some(IndexMap::from([("e1".to_owned(), 2)])));
    let Some(WorkflowTriggerPayload::Git(git)) = &run.trigger_payload else { panic!("the payload is lost") };
    assert_eq!((git.sha.as_str(), git.pr.as_ref().map(|pr| pr.number)), ("abc", Some(7)));

    assert_eq!(run.blocks.keys().collect::<Vec<_>>(), ["a"]);
    let block = &run.blocks["a"];
    assert_eq!((block.attempt, block.queued_at.as_deref(), block.session_id.as_deref()), (2, None, Some("s")));
    assert_eq!((block.output.as_ref(), block.extra.get("mystery")), (Some(&Value::Null), Some(&true.into())));
    assert_eq!(block.error, Some(WorkflowBlockError::new(WorkflowBlockErrorKind::Timeout, "")));
    let skipped: Vec<_> = block.selection.iter().flat_map(|selection| &selection.skipped).map(|skip| skip.why.as_str()).collect();
    assert_eq!(skipped, ["unavailable", "notSeeded"]);
    assert_eq!(block.hops.as_ref().unwrap()[0].agent, "claude");
    let pass = &block.passes.as_ref().unwrap()[0];
    assert_eq!((pass.pass, pass.report.as_ref().map(|report| report.summary.as_str())), (1, Some("ok")));

    let gate = &run.gates.as_ref().unwrap()["g"];
    assert!(is_gate_waiting(gate) && !is_gate_waiting_for_person(gate));
    assert_eq!((gate.choices[0].id.as_str(), gate.choices[0].color, gate.decider.label.as_str()), ("ok", None, "all"));
}

/// A status this build does not know is neither active nor to run, as TS's comparisons read it: nothing is executed again because of it.
#[test]
fn an_unknown_status_is_never_run_again() {
    let summary: WorkflowRunSummary = read(r#"{ "id": "r", "status": "archived" }"#);
    assert!(!is_run_active(summary.status));
    let block: WorkflowBlockRun = read(r#"{ "nodeId": "a", "type": "telepathy", "status": "parked" }"#);
    assert_eq!((block.status, block.r#type), (WorkflowBlockStatus::Cancelled, WorkflowNodeType::Note));
}

/// What a run holds is written back as it was read, unknown keys of the run, its blocks and its gates included.
#[test]
fn a_run_is_rewritten_as_it_was_read() {
    let summary = r#"{"id":"r","workflowId":"w","workflowName":"W","status":"succeeded","trigger":{"kind":"manual"},"test":false,"queuedAt":"t","pendingGates":1,"newer":{"a":null}}"#;
    assert_eq!(json::stringify(&read::<WorkflowRunSummary>(summary)), summary);
    let block = r#"{"nodeId":"a","name":"A","type":"code","status":"succeeded","attempt":1,"output":null,"logs":{"stdoutBytes":3,"stderrBytes":0},"pass":2,"newer":1}"#;
    assert_eq!(json::stringify(&read::<WorkflowBlockRun>(block)), block);
    let payload = r#"{"kind":"subworkflow","input":null,"parentRunId":"p","parentNodeId":"n","untrusted":true}"#;
    assert_eq!(json::stringify(&read::<WorkflowTriggerPayload>(payload)), payload);
}
