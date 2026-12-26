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
