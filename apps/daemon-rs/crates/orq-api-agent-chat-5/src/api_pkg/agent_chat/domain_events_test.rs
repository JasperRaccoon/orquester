//! What the hand-written serde of [`DomainEvent`] promises a log reader.
use super::*;
use serde_json::json;

fn line(r#type: &str, payload: Value) -> Value {
    json!({"eventId": "e1", "threadId": "t1", "occurredAt": "2026-01-01T00:00:00.000Z", "commandId": null, "causationEventId": "r1",
        "metadata": {"adapterKey": "claude", "newer": 1}, "type": r#type, "payload": payload, "seq": 3})
}

/// A log line reads and writes back byte for byte, with `seq` last and the metadata's unknown keys kept.
#[test]
fn a_known_event_round_trips() {
    let activity = json!({"kind": "activity", "id": "a1", "tone": "tool", "activityKind": "tool.started", "summary": "Run",
        "payload": {"toolUseId": "c1"}, "turnId": null, "createdAt": "x", "updatedAt": "x"});
    for (name, payload) in [
        ("thread.message-sent", json!({"messageId": "m1", "role": "assistant", "text": "hi", "streaming": true, "turnId": "u1", "messageKind": "answer"})),
        ("thread.activity-appended", json!({"activity": activity})),
        ("thread.session-set", json!({"session": {"status": "ready", "activeTurnId": null}, "turn": {"turnId": "u1", "totalCostUsd": 0.5}})),
        ("thread.turn-interrupt-requested", json!({"turnId": null})),
    ] {
        let text = line(name, payload).to_string();
        let event: DomainEvent = serde_json::from_str(&text).unwrap();
        assert_eq!((event.seq, event.type_name()), (3, name));
        assert_eq!(event.event_type(), DomainEventType::from_name(name));
        assert_eq!(serde_json::to_string(&event).unwrap(), text);
    }
}

/// A newer host's event type, and a payload that does not read, decode (§8) and are relayed as read.
#[test]
fn an_unknown_event_is_kept_whole() {
    for value in [line("thread.newer", json!({"x": [1]})), line("thread.runtime-mode-set", json!({"runtimeMode": 5}))] {
        let event: DomainEvent = serde_json::from_value(value.clone()).unwrap();
        assert!(matches!(event.body, DomainEventBody::Unknown(_)) && event.event_type().is_none());
        assert_eq!(serde_json::to_string(&event).unwrap(), value.to_string());
    }
}

/// An odd optional field reads as absent; the event survives.
#[test]
fn an_odd_optional_field_is_absent() {
    let payload = json!({"messageId": "m1", "role": "user", "text": "hi", "streaming": false, "turnId": null, "context": [{"kind": "file", "label": "a"}, 5], "interactionMode": 7});
    let event: DomainEvent = serde_json::from_value(line("thread.message-sent", payload)).unwrap();
    let sent = event.as_message_sent().unwrap().payload;
    assert_eq!((sent.context.as_ref().unwrap().len(), sent.interaction_mode), (1, None));
}

/// TS casts a payload: a required field that is missing or odd does not lose the event, or the fold would drop a message, a
/// turn or an answered approval TS keeps.
#[test]
fn an_odd_required_field_keeps_the_event() {
    let read = |name: &str, payload: Value| -> DomainEvent {
        let value = line(name, payload);
        let event: DomainEvent = serde_json::from_value(value.clone()).unwrap();
        assert_eq!(event.event_type(), DomainEventType::from_name(name), "{name} does not read");
        assert_eq!(rt::json::stringify(&event), rt::json::stringify(&value), "and is passed on as it came");
        event
    };
    // A newer host's permission mode is kept as it came.
    let mode = line("thread.runtime-mode-set", json!({"runtimeMode": "newer"}));
    assert_eq!(serde_json::to_value(read("thread.runtime-mode-set", mode["payload"].clone())).unwrap(), mode);
    let created = read("thread.created", json!({"cwd": "/p", "adapter": "codex", "home": "newer", "runtimeMode": "auto", "modelSelection": null}));
    let created = created.as_created().unwrap().payload;
    assert_eq!((created.cwd.as_str(), created.title.as_str(), created.home), ("/p", "", AccountHomeKind::Unknown("newer")));

    let sent = read("thread.message-sent", json!({"messageId": "m1", "role": "newer", "text": "hi", "turnId": 5}));
    let sent = sent.as_message_sent().unwrap().payload;
    assert_eq!((sent.role, sent.text.as_str(), &sent.turn_id), (ThreadMessageRole::Unknown("newer"), "hi", &None));

    let turn = read("thread.turn-start-requested", json!({"messageId": "m1", "interactionMode": "newer", "settled": {"state": "newer"}}));
    let turn = turn.as_turn_start_requested().unwrap().payload;
    assert_eq!((turn.interaction_mode, turn.settled.as_ref().unwrap().state), (InteractionMode::Unknown("newer"), TurnState::Unknown("newer")));

    let answer = read("thread.approval-response-requested", json!({"requestId": "r1", "decision": "newer"}));
    assert_eq!(answer.as_approval_response_requested().unwrap().payload.request_id, "r1");

    let diff = read("thread.turn-diff-completed", json!({"turnCount": 2.0, "turnId": "u1", "ref": "r", "status": "newer", "completedAt": "x"}));
    let diff = diff.as_turn_diff_completed().unwrap().payload;
    assert_eq!((diff.turn_count, diff.status, diff.files.len()), (2, CheckpointStatus::Unknown("newer"), 0));

    read("thread.turn-interrupt-requested", json!({}));
    read("thread.reverted", json!({}));
    read("thread.deleted", json!({"deletedAt": 5}));
}

/// Of the envelope only `seq` and `type` must read; an odd metadata key does not lose the others.
#[test]
fn an_odd_envelope_field_keeps_the_event() {
    let mut value = line("thread.reverted", json!({"turnCount": 1}));
    value["metadata"]["requestId"] = json!(7);
    value["commandId"] = json!({});
    let event: DomainEvent = serde_json::from_value(value.clone()).unwrap();
    assert_eq!((event.metadata.adapter_key.as_deref(), &event.metadata.request_id, &event.command_id), (Some("claude"), &None, &None));
    value["metadata"] = Value::Null;
    assert_eq!(serde_json::from_value::<DomainEvent>(value.clone()).unwrap().metadata, DomainEventMetadata::default());
    value["seq"] = json!("3");
    assert!(serde_json::from_value::<DomainEvent>(value).is_err());
}
