use super::*;
use rt::json;
use serde_json::json;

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
    assert_eq!((run.id.as_str(), run.status, run.duration_ms), ("r1", WorkflowRunStatus::Running, None));
    assert_eq!(run.skip_reason.map(|reason| reason.as_str()), Some("paused"));
    assert_eq!((run.trigger.kind.as_str(), run.trigger.text.as_deref()), ("webhook", Some("From a hook")));
    assert_eq!(run.temp_project, Some(WorkflowRunTempProject { path: "/tmp/p".into(), ..Default::default() }));
    assert_eq!((run.summary.extra.get("later"), run.taken_edges.as_slice()), (Some(&1.into()), &["e1".to_owned()][..]));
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
    assert_eq!((gate.choices[0].id.as_str(), gate.choices[0].color.map(|color| color.as_str()), gate.decider.label.as_str()), ("ok", Some("teal"), "all"));
}

/// A status this build does not know is neither active nor to run, as TS's comparisons read it: nothing is executed again because of it.
#[test]
fn an_unknown_status_is_never_run_again() {
    let summary: WorkflowRunSummary = read(r#"{ "id": "r", "status": "archived" }"#);
    assert!(!is_run_active(summary.status));
    let block: WorkflowBlockRun = read(r#"{ "nodeId": "a", "type": "telepathy", "status": "parked" }"#);
    assert_eq!((block.status.as_str(), block.r#type.as_str()), ("parked", "telepathy"));
}

/// What another version said of a hop, a selection or a gate's decider goes on with a copy that changed.
#[test]
fn unknown_keys_within_a_block_or_a_gate_stay_in_a_changed_copy() {
    let block = r#"{"nodeId":"a","name":"A","type":"agent","status":"running","attempt":1,"selection":{"chosen":null,"reason":"r","skipped":[],"odds":1},"hops":[{"speed":"fast","agent":"claude","model":"m","accountId":"x","sessionId":"s","startedAt":"t","via":"initial"}]}"#;
    let mut run: WorkflowBlockRun = read(block);
    let hops = run.hops.as_mut().unwrap();
    hops[0].ended_at = Some("u".into());
    hops.push(AgentHop::default());
    run.selection.as_mut().unwrap().reason = "s".into();
    let mut expected = json::parse(block).unwrap();
    expected["hops"][0]["endedAt"] = "u".into();
    expected["hops"].as_array_mut().unwrap().push(json::to_value(&AgentHop::default()));
    expected["selection"]["reason"] = "s".into();
    assert_eq!(json::stringify(&run), json::stringify(&expected));

    let gate = r#"{"gateId":"g","choices":[{"id":"yes","label":"Yes","comment":"none","icon":"tick"}],"decider":{"kind":"human","label":"you","since":3}}"#;
    let mut waiting: WorkflowGateState = read(gate);
    assert_eq!(json::stringify(&waiting), gate);
    waiting.cancelled = Some(true);
    assert_eq!(json::stringify(&waiting), gate.replace("\"since\":3}}", "\"since\":3},\"cancelled\":true}"));
}

/// What a run holds is written back as it was read, unknown keys of the run, its blocks and its gates included.
#[test]
fn a_run_is_rewritten_as_it_was_read() {
    // Another version's: values, settings and keys this build does not know, at every level of the definition.
    let foreign = json!({
        "id": "r", "workflowId": "w", "workflowName": "W", "status": "archived", "trigger": { "kind": "webhook", "hook": 1 }, "test": "no", "queuedAt": "t",
        "definition": {
            "id": "w", "revision": "v2", "project": { "kind": "existing", "projectPath": "/p", "branch": "b" }, "settings": { "overlap": "interleave", "calm": true },
            "nodes": [
                { "id": "a", "name": "A", "type": "telepathy", "position": null, "config": { "wave": 1 }, "aura": "blue" },
                { "id": "b", "type": "if", "config": { "combine": "most", "rules": [{ "left": "x", "op": "resembles", "right": 5 }] } },
                { "id": "c", "type": "wait", "config": { "kind": "moon", "phase": "full" } },
                { "id": "d", "type": "agent", "config": 3 },
            ],
            "edges": [{ "id": "e", "source": "a", "target": "b", "loop": { "until": "dawn" } }],
            "inputs": [{ "name": "n", "type": "colour" }],
        },
        "triggerPayload": { "kind": "webhook", "body": {} }, "blocks": { "a": { "nodeId": "a", "status": "parked", "mood": 1 }, "b": null },
        "startedBy": { "kind": "robot" }, "gates": { "g": 5 },
    });
    let mut run: WorkflowRun = json::from_ref(&foreign).unwrap();
    assert_eq!(json::to_value(&run), foreign);
    run.status = WorkflowRunStatus::Interrupted;
    run.error = Some("over".into());
    let mut expected = foreign;
    expected["status"] = "interrupted".into();
    expected["error"] = "over".into();
    assert_eq!(json::to_value(&run), expected);

    let summary = r#"{"id":"r","workflowId":"w","workflowName":"W","status":"succeeded","trigger":{"kind":"manual"},"test":false,"queuedAt":"t","pendingGates":1,"newer":{"a":null}}"#;
    assert_eq!(json::stringify(&read::<WorkflowRunSummary>(summary)), summary);
    let block = r#"{"nodeId":"a","name":"A","type":"code","status":"succeeded","attempt":1,"output":null,"logs":{"stdoutBytes":3,"stderrBytes":0},"pass":2,"newer":1}"#;
    assert_eq!(json::stringify(&read::<WorkflowBlockRun>(block)), block);
    let payload = r#"{"kind":"subworkflow","input":null,"parentRunId":"p","parentNodeId":"n","untrusted":true}"#;
    assert_eq!(json::stringify(&read::<WorkflowTriggerPayload>(payload)), payload);
}
