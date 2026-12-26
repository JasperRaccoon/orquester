//! `run.json` as these types read and write it: the TS modules have no test of their own for it.
use super::*;
use orq_api_5::api_pkg::{WorkflowBlockStatus, WorkflowRunStatus};
use serde_json::json;

fn run_json() -> Value {
    let definition = json!({
        "id": "w1", "name": "Nightly", "enabled": true, "revision": 3,
        "project": { "kind": "existing", "projectPath": "/w/ws/app" },
        "settings": {
            "overlap": "skip", "maxConcurrent": 2, "timezone": "UTC", "notify": { "onFailure": true, "onSuccess": false }, "keepFailedTempDays": 3
        },
        "nodes": [], "edges": [], "createdAt": "2026-09-28T09:00:00.000Z", "updatedAt": "2026-09-28T09:00:00.000Z"
    });
    let block = |id: &str, waiting_on: Value| json!({ "nodeId": id, "name": id, "type": "agent", "status": "waiting", "attempt": 1, "waitingOn": waiting_on });
    json!({
        "version": 1, "id": "r1", "workflowId": "w1", "workflowName": "Nightly", "status": "running", "trigger": { "kind": "manual" }, "test": false,
        "queuedAt": "2026-09-28T10:00:00.000Z", "fromTheFuture": { "a": 1 },
        "definition": definition, "triggerPayload": null,
        "blocks": {
            "A": block("A", json!({
                "kind": "agent", "sessionId": "s1", "commandId": "c1", "command": "answer", "baseline": null, "deadlineAt": "d", "phase": "watching",
                "state": { "attempts": 2 }, "later": true
            })),
            "P": block("P", json!({ "kind": "process", "pid": 0, "starttime": 0, "attemptDir": "/a", "deadlineAt": "d", "spawning": true })),
            "T": block("T", json!({ "kind": "timer", "until": "u", "purpose": "retry-delay" })),
            "S": block("S", json!({ "kind": "child-run", "runId": "r2" })),
            "H": block("H", json!({ "kind": "http", "method": "GET", "startedAt": "s" })),
            "G": block("G", json!({
                "kind": "gate", "gateId": "g1", "openedAt": "o", "phase": "agent", "phaseStartedAt": "o", "phaseDeadlineAt": "p",
                "decider": { "kind": "agent", "label": "Reviewer" },
                "agent": {
                    "sessionId": "s2", "commandId": "", "command": "turn", "baseline": { "n": 1 }, "deadlineAt": "d", "phase": "starting", "state": {}
                },
                "reminders": 1, "turnEnded": true, "launcher": { "commandId": "c2" }, "loopLimit": { "edgeId": "e1", "handle": "success" }
            })),
            "N": block("N", json!({ "kind": "satellite", "orbit": 7 })),
            "L": {
                "nodeId": "L", "name": "L", "type": "code", "status": "pending", "attempt": 0, "pass": 2, "unknownKey": "kept",
                "passes": [{
                    "status": "cancelled", "attempt": 1, "output": null, "pass": 1, "outputFile": "/a/output.json",
                    "interruptedFrom": { "kind": "child-run", "runId": "r3" }
                }],
                "passAttemptBase": 1, "loopEdgeId": "e1"
            }
        },
        "takenEdges": ["e1"], "deadEdges": [], "finalOutput": null, "loopCounters": { "e1": 1 }, "depth": 0, "queuedFor": "capacity",
        "seededOutputs": { "A": null }, "gateNotices": { "g1": "o" }
    })
}

#[test]
fn a_run_is_written_back_as_it_was_read() {
    let read: PersistedRun = json::from_value(run_json()).unwrap();
    assert_eq!(json::to_value(&read), run_json());
    assert_eq!(read.as_read, None, "nothing of it is held twice");

    assert_eq!((read.status, read.id.as_str()), (WorkflowRunStatus::Running, "r1"));
    let kinds: Vec<&str> = read.blocks.values().filter_map(|block| block.waiting_on.as_ref()).map(WaitingOn::kind).collect();
    assert_eq!(kinds, ["agent", "process", "timer", "child-run", "http", "gate", "satellite"]);
    assert_eq!(read.blocks["A"].waiting_on.as_ref().and_then(WaitingOn::as_agent).unwrap().command, AgentWaitCommand::Answer);
    assert_eq!(read.blocks["G"].waiting_on.as_ref().and_then(WaitingOn::as_gate).unwrap().loop_limit.as_ref().unwrap().edge_id, "e1");
    assert!(matches!(read.blocks["N"].waiting_on, Some(WaitingOn::Other(_))));
    let looped = &read.blocks["L"];
    assert_eq!((looped.status, looped.pass, &looped.block.passes), (WorkflowBlockStatus::Pending, Some(2), &None));
    let pass = &looped.passes.as_ref().unwrap()[0];
    assert_eq!((pass.output.as_ref(), pass.output_file.as_deref()), (Some(&Value::Null), Some("/a/output.json")));
    assert_eq!(pass.interrupted_from.as_ref().map(WaitingOn::kind), Some("child-run"));
}

#[test]
fn a_run_of_an_older_build_reads_with_defaults() {
    let mut older = run_json();
    let fields = older.as_object_mut().unwrap();
    for key in ["triggerPayload", "takenEdges", "deadEdges", "depth", "seededOutputs", "gateNotices", "queuedFor", "loopCounters", "finalOutput"] {
        fields.remove(key);
    }
    fields["blocks"]["G"]["waitingOn"] = json!({ "kind": "gate", "gateId": "g1", "loopLimit": { "edgeId": "e1" }, "reminders": "many" });
    let read: PersistedRun = json::from_value(older).unwrap();
    assert_eq!((read.depth, read.final_output.as_ref(), read.taken_edges.len()), (0, None, 0));
    let gate = read.blocks["G"].waiting_on.as_ref().and_then(WaitingOn::as_gate).unwrap();
    assert_eq!((gate.gate_id.as_str(), &gate.loop_limit, gate.reminders), ("g1", &None, None));
}

fn keys<T>(map: &Option<IndexMap<String, T>>) -> Option<Vec<&str>> {
    map.as_ref().map(|map| map.keys().map(String::as_str).collect())
}

/// TS casts `run.json`: one odd field never costs the run, the block, or the wait a restarted daemon resumes.
#[test]
fn odd_fields_never_lose_the_run_or_its_waits() {
    let mut odd = run_json();
    let gate = json!({
        "kind": "gate", "gateId": "g1", "phase": "committee", "phaseDeadlineAt": 7, "decider": { "kind": "oracle", "label": "Delphi" },
        "agent": { "sessionId": "s2", "command": "summon", "state": null, "deadlineAt": "d" }, "turnEnded": "yes", "escalatedAt": null,
        "launcher": { "commandId": "c2", "delivered": 1 }, "loopLimit": { "edgeId": "e1", "handle": "success" }
    });
    let over = json!({
        "triggerPayload": { "kind": "webhook" }, "takenEdges": ["e1", 2], "deadEdges": null, "startedBy": { "kind": "robot" }, "depth": "deep",
        "gates": { "g1": { "gateId": "g1", "phase": "committee" }, "g2": 5 }, "loopCounters": { "e1": 1, "e2": "two" }, "loopLimits": [],
        "parkedMs": "long", "seededOutputs": 1, "queuedFor": "luck", "subWorkflows": { "w2": { "id": "w2" }, "w3": run_json()["definition"] },
        "parentAttempt": {}, "gateNotices": { "g1": "o", "g2": 1 }, "fromNodeId": 3, "usePinned": "no"
    });
    odd.as_object_mut().unwrap().extend(over.as_object().unwrap().clone());
    odd["blocks"]["G"]["waitingOn"] = gate;
    odd["blocks"]["P"]["waitingOn"] = json!({ "kind": "process", "pid": 41, "starttime": 9, "attemptDir": "/a", "spawning": "no" });
    odd["blocks"]["L"]["outputFile"] = 1.into();
    odd["blocks"]["L"]["passAttemptBase"] = "one".into();
    odd["blocks"]["L"]["passes"][0]["outputFile"] = false.into();
    odd["blocks"]["X"] = "not a block".into();

    let read: PersistedRun = json::from_value(odd).unwrap();
    assert_eq!((read.id.as_str(), read.depth), ("r1", 0));
    assert_eq!(read.trigger_payload.as_ref().map(|payload| payload.kind().as_str()), Some("webhook"));
    assert_eq!(read.started_by, Some(WorkflowRunStartedBy::Other(json!({ "kind": "robot" }))));
    assert_eq!((read.taken_edges.as_slice(), read.dead_edges.len()), (["e1".to_owned()].as_slice(), 0));
    assert_eq!(keys(&read.gates), Some(vec!["g1"]));
    assert_eq!(keys(&read.loop_counters), Some(vec!["e1"]));
    assert_eq!(keys(&read.gate_notices), Some(vec!["g1"]));
    assert_eq!(keys(&read.sub_workflows), Some(vec!["w2", "w3"]));
    assert_eq!((&read.loop_limits, read.parked_ms, read.parent_attempt), (&None, None, None));
    assert_eq!(read.queued_for.map(|queued_for| queued_for.as_str()), Some("luck"));
    assert_eq!(read.blocks.len(), 8, "only what is no object is dropped");

    // The gate a restart re-awaits: an unreadable wait would open a second one.
    let gate = read.blocks["G"].waiting_on.as_ref().and_then(WaitingOn::as_gate).unwrap();
    assert_eq!((gate.gate_id.as_str(), gate.decider.label.as_str(), gate.turn_ended), ("g1", "Delphi", None));
    assert_eq!(gate.agent.as_ref().map(|agent| (agent.session_id.as_str(), agent.state.len())), Some(("s2", 0)));
    assert_eq!(gate.launcher, Some(GateWaitLauncher { command_id: "c2".into(), delivered: None }));
    assert_eq!(gate.loop_limit.as_ref().map(|limit| limit.edge_id.as_str()), Some("e1"));
    let Some(WaitingOn::Process(process)) = &read.blocks["P"].waiting_on else { panic!("{:?}", read.blocks["P"].waiting_on) };
    assert_eq!((process.pid, process.starttime, process.attempt_dir.as_str(), process.spawning), (41, 9, "/a", None));
    let looped = &read.blocks["L"];
    assert_eq!((&looped.output_file, looped.pass_attempt_base), (&None, None));
    let interrupted = looped.passes.as_ref().unwrap()[0].interrupted_from.as_ref();
    assert_eq!(interrupted.map(WaitingOn::kind), Some("child-run"), "the interruption is still settled");

    for blocks in [Value::Null, json!("none")] {
        let mut blockless = run_json();
        blockless["blocks"] = blocks;
        assert!(json::from_value::<PersistedRun>(blockless).is_err());
    }
}

/// A frozen definition is only cast too: one recorded before a block's option existed lacks the default the schema now fills in.
#[test]
fn a_frozen_definition_without_the_schemas_defaults_reads() {
    let rule = json!({ "left": "{{ input }}", "op": "exists" });
    let configs = [
        ("trigger.manual", json!({})),
        ("trigger.schedule", json!({ "preset": { "kind": "hours", "every": 2 }, "cron": "0 */2 * * *" })),
        ("trigger.git", json!({ "repo": { "kind": "project" }, "event": { "kind": "push" } })),
        ("agent", json!({ "prompt": { "kind": "text", "text": "Do it" }, "chain": [{ "agent": "claude", "model": "opus" }] })),
        ("code", json!({ "source": "" })),
        ("shell", json!({ "script": "ls" })),
        ("http", json!({ "url": "https://x.test" })),
        ("if", json!({ "rules": [rule] })),
        ("switch", json!({ "cases": [{ "label": "A", "rules": [rule] }] })),
        ("merge", json!({})),
        ("stop", json!({})),
        ("wait", json!({ "kind": "duration", "minutes": 5 })),
        ("gate", json!({ "question": "Ship?", "choices": [{ "id": "yes", "label": "Yes" }] })),
        ("workflow", json!({ "workflowId": "w2" })),
        ("note", json!({})),
    ];
    for (kind, config) in configs {
        let mut run = run_json();
        run["definition"]["nodes"] = json!([{ "id": "n", "name": "N", "type": kind, "position": { "x": 0, "y": 0 }, "config": config }]);
        run["definition"]["edges"] = json!([{ "id": "e", "source": "n", "sourceHandle": "success", "target": "n", "loop": { "maxLoops": 2 } }]);
        run["definition"].as_object_mut().unwrap().remove("settings");
        if let Err(error) = json::from_value::<PersistedRun>(run) {
            panic!("{kind}: {error:?}");
        }
    }
}

/// No TS counterpart: the engine sets `output`, `outputTruncated` and `outputFile` one after the other, then the handle.
#[test]
fn a_blocks_output_file_is_written_behind_its_output() {
    for text in [
        r#"{"nodeId":"a","name":"A","type":"shell","status":"succeeded","attempt":1,"output":"x","outputTruncated":true,"outputFile":"/f","handle":"success","endedAt":"t","passes":[{"pass":1,"status":"succeeded","attempt":1,"output":"y","outputTruncated":true,"outputFile":"/g","handle":"success"}]}"#,
        r#"{"nodeId":"a","name":"A","type":"shell","status":"succeeded","attempt":1,"output":"x","handle":"success"}"#,
    ] {
        let block: PersistedBlockState = rt::json::parse_as(text).unwrap();
        assert_eq!(rt::json::stringify(&block), text);
    }
}
