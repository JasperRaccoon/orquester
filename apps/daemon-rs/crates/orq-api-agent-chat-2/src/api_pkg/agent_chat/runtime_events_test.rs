//! No TS test file covers this module alone; these pin what the Rust shape adds: the flat JSON of an event and its nulls.
use super::*;
use serde_json::json;

fn round_trip(value: Value) -> RuntimeEvent {
    let event: RuntimeEvent = serde_json::from_value(value.clone()).unwrap();
    assert_eq!(rt::json::stringify(&event), rt::json::stringify(&value));
    event
}

/// An event is one flat object, envelope first, and loses nothing on the way through the struct.
#[test]
fn an_event_round_trips_as_one_flat_object() {
    let event = round_trip(json!({
        "eventId": "e1", "threadId": "t1", "createdAt": "2026-01-01T00:00:00.000Z", "turnId": "u1",
        "raw": { "source": "acp.grok.extension", "payload": null },
        "type": "task.completed",
        "payload": {
            "taskType": "subagent", "agentIndex": 0, "phases": [{ "index": 1, "title": "a" }],
            "taskId": "k1", "status": "stopped", "usage": { "totalTokens": 12, "durationMs": 5 }, "exitCode": -1
        }
    }));
    let task = event.as_task_completed().unwrap();
    assert_eq!((task.turn_id.as_deref(), task.payload.agent_index), (Some("u1"), Some(0)));
    assert!(event.as_task_updated().is_none() && !is_historical_runtime_event(&event));
}

/// `detail: null`, `stopReason: null` and unknown usage keys are data, not absence.
#[test]
fn explicit_nulls_and_unknown_usage_keys_survive() {
    let event = round_trip(json!({
        "eventId": "e1", "threadId": "t1", "createdAt": "now", "raw": { "source": "history.replay", "payload": {} },
        "type": "turn.completed",
        "payload": {
            "state": "completed", "stopReason": null,
            "tokenUsage": { "usageScope": "main_agent", "hasSubagents": false, "usageStatus": "partial", "inputTokens": 3, "later": 1 }
        }
    }));
    assert!(is_historical_runtime_event(&event));
    let warning = round_trip(json!({
        "eventId": "e2", "threadId": "t1", "createdAt": "now", "type": "runtime.warning", "payload": { "message": "m", "detail": null }
    }));
    assert_eq!(warning.as_runtime_warning().unwrap().payload.detail, Some(Value::Null));
}

/// The nesting rule of `classifyTaskAgentKind`, whose TS test lives with `contracts.test.ts`.
#[test]
fn a_nested_task_without_a_type_is_background() {
    let kind = |task_type, agent_id| classify_task_agent_kind(ClassifyTaskAgentKindInput { task_type, agent_id });
    assert_eq!(kind(None, None), TaskAgentKind::Agent);
    assert_eq!(kind(None, Some("a1")), TaskAgentKind::Background);
    assert_eq!(kind(None, Some(" ")), TaskAgentKind::Agent);
    assert_eq!(kind(Some("subagent"), Some("a1")), TaskAgentKind::Agent);
    assert_eq!(kind(Some("goal"), None), TaskAgentKind::Background);
}
