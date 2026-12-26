//! Port of apps/daemon/src/agent-status-grok.test.ts
use super::*;
use serde_json::json;

fn grok(event: &str, payload: Value) -> Option<HookEventClass> {
    classify_agent_event(AgentEventSource::Grok, event, Some(&payload))
}

/// "grok Stop counts as done only for a completed turn"
#[test]
fn stop_counts_as_done_only_for_a_completed_turn() {
    assert_eq!(grok("Stop", json!({ "reason": "end_turn" })), Some(HookEventClass::Done));
    // Observe-only teardown fires Stop too: that is not a finished turn.
    assert_eq!(grok("Stop", json!({ "reason": "channel_closed" })), None);
    assert_eq!(grok("Stop", json!({ "reason": "shutdown" })), None);
    assert_eq!(grok("Stop", json!({})), None);
    assert_eq!(grok("Stop", Value::Null), None);
}

/// "grok attention events map to waiting"
#[test]
fn attention_events_map_to_waiting() {
    assert_eq!(grok("Notification", json!({})), Some(HookEventClass::Waiting));
    assert_eq!(grok("PermissionDenied", json!({})), Some(HookEventClass::Waiting));
}

/// "grok progress events map to working"
#[test]
fn progress_events_map_to_working() {
    assert_eq!(grok("UserPromptSubmit", json!({})), Some(HookEventClass::Working));
    assert_eq!(grok("PreToolUse", json!({})), Some(HookEventClass::Working));
}

/// "unknown grok events are ignored"
#[test]
fn unknown_events_are_ignored() {
    assert_eq!(grok("PostToolUse", json!({})), None);
    assert_eq!(grok("SessionStart", json!({})), None);
    assert_eq!(grok("", json!({})), None);
}
