//! `sameSessionState` compares cursors by reference in TS; here the event answers for the reference.
use super::{NextSessionStateInput, next_session_state, same_session_state};
use orq_api_agent_chat_13::api_pkg::agent_chat::{RuntimeEvent, ThreadSessionState};
use serde_json::{Value, json};

fn is_repeat(event_type: &str, payload: Value, previous: &ThreadSessionState) -> bool {
    let event: RuntimeEvent = serde_json::from_value(json!({
        "eventId": "e1", "threadId": "th", "createdAt": "2026-09-21T10:00:00.000Z", "type": event_type, "payload": payload
    }))
    .unwrap();
    let next = next_session_state(NextSessionStateInput { event: &event, previous });
    same_session_state(previous, &next, &event)
}

fn ready(cursor: Value) -> ThreadSessionState {
    serde_json::from_value(json!({ "status": "ready", "activeTurnId": null, "resumeCursor": cursor })).unwrap()
}

#[test]
fn a_cursor_carried_over_is_the_same_and_an_object_an_adapter_brings_is_not() {
    let object = json!({ "threadId": "p1" });
    // Nothing changed: Claude's repeated status frames must write nothing.
    assert!(is_repeat("session.state.changed", json!({ "state": "ready" }), &ready(object.clone())));
    assert!(is_repeat("session.started", json!({}), &ready(object.clone())));
    // A cursor the provider supplied is a fact of its own, however equal; a string compares by value.
    assert!(!is_repeat("session.started", json!({ "resume": object }), &ready(object.clone())));
    assert!(is_repeat("session.started", json!({ "resume": "p1" }), &ready("p1".into())));
    assert!(!is_repeat("session.started", json!({ "resume": "p2" }), &ready("p1".into())));
}

#[test]
fn a_status_or_an_error_that_moved_is_not_the_same() {
    let previous = ready("p1".into());
    assert!(!is_repeat("session.state.changed", json!({ "state": "running" }), &previous));
    assert!(!is_repeat("session.state.changed", json!({ "state": "error", "reason": "quota" }), &previous));
}
