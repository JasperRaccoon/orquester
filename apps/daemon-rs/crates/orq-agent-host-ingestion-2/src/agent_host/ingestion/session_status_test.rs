//! Port of apps/daemon/src/agent-host/ingestion/session-status.test.ts
use super::test_harness::{RuntimeEventOverrides, runtime_event_json};
use orq_agent_host_ingestion_1::agent_host::ingestion::session_status::{NextSessionStateInput, next_session_state};
use orq_api_agent_chat_13::api_pkg::agent_chat::{ThreadSessionState, ThreadSessionStatus};
use serde_json::{Value, json};

fn running() -> ThreadSessionState {
    ThreadSessionState { active_turn_id: Some("turn-1".into()), ..ThreadSessionState::new(ThreadSessionStatus::Running) }
}

fn next(r#type: &str, payload: Value, turn_id: Option<&str>, previous: &ThreadSessionState) -> ThreadSessionState {
    let event = runtime_event_json(r#type, payload, RuntimeEventOverrides { turn_id: turn_id.map(str::to_owned), ..Default::default() });
    next_session_state(NextSessionStateInput { event: &event, previous })
}

// nextSessionState (§5.1 turn model)

/// "a failed turn leaves running for error, with the message"
#[test]
fn a_failed_turn_leaves_running_for_error_with_the_message() {
    let next = next("turn.completed", json!({ "state": "failed", "errorMessage": "context overflow" }), Some("turn-1"), &running());
    assert_eq!(next.status, ThreadSessionStatus::Error);
    assert_eq!(next.last_error.as_deref(), Some("context overflow"));
}

/// "an interrupted turn leaves no lastError on the head"
#[test]
fn an_interrupted_turn_leaves_no_last_error_on_the_head() {
    let previous = ThreadSessionState { last_error: Some("stale".into()), ..running() };
    let next = next("turn.completed", json!({ "state": "interrupted" }), Some("turn-1"), &previous);
    assert_eq!(next.last_error, None);
}

/// "session.exited always clears the active turn"
#[test]
fn session_exited_always_clears_the_active_turn() {
    let next = next("session.exited", json!({ "recoverable": false, "exitKind": "error", "reason": "exit 1" }), None, &running());
    let expected = ThreadSessionState { last_error: Some("exit 1".into()), ..ThreadSessionState::new(ThreadSessionStatus::Stopped) };
    assert_eq!(next, expected);
}

/// "a graceful exit carries no error"
#[test]
fn a_graceful_exit_carries_no_error() {
    let previous = ThreadSessionState { last_error: Some("old".into()), ..running() };
    let next = next("session.exited", json!({ "recoverable": true, "exitKind": "graceful" }), None, &previous);
    assert_eq!(next.last_error, None);
}

/// "thread.started during an active turn preserves running and records the provider id"
#[test]
fn thread_started_during_an_active_turn_preserves_running_and_records_the_provider_id() {
    let next = next("thread.started", json!({ "providerThreadId": "prov-1" }), None, &running());
    assert_eq!(next.status, ThreadSessionStatus::Running);
    assert_eq!(next.active_turn_id.as_deref(), Some("turn-1"));
    assert_eq!(next.provider_thread_id.as_deref(), Some("prov-1"));
}

/// "a session state that cannot hold a turn drops the active turn"
#[test]
fn a_session_state_that_cannot_hold_a_turn_drops_the_active_turn() {
    let next = next("session.state.changed", json!({ "state": "ready" }), None, &running());
    assert_eq!(next.active_turn_id, None);
}

/// "session.started keeps the resume cursor the adapter reported"
#[test]
fn session_started_keeps_the_resume_cursor_the_adapter_reported() {
    let idle = ThreadSessionState::new(ThreadSessionStatus::Idle);
    let next = next("session.started", json!({ "resume": { "cursor": 7 } }), None, &idle);
    assert_eq!(next.resume_cursor, Some(json!({ "cursor": 7 })));
}
