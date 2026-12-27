//! Port of packages/api/src/agent-chat/compaction.test.ts
use super::super::thread::{ThreadActivityTone, ThreadMessageItem, ThreadMessageRole};
use super::*;
use serde_json::{Value, json};

const AT: &str = "2026-01-01T00:00:00.000Z";

fn activity(activity_kind: &str, payload: Value) -> ThreadActivityItem {
    ThreadActivityItem {
        turn_id: Some("t1".into()),
        ..ThreadActivityItem::new(format!("{activity_kind}:1"), ThreadActivityTone::Info, activity_kind, payload, AT)
    }
}

fn owned(agent_id: &str, row: ThreadActivityItem) -> ThreadActivityItem {
    ThreadActivityItem { agent_id: Some(agent_id.into()), ..row }
}

fn settled(row: ThreadActivityItem) -> bool {
    is_settled_conversation_compaction(&row.into())
}

/// a context-compaction row is settled unless it says it is running or failed
#[test]
fn a_context_compaction_row_is_settled_unless_running_or_failed() {
    let settled = |payload| settled(activity("context-compaction", payload));
    // An old log recorded only the settled marker, with no state at all.
    assert!(settled(json!({})));
    assert!(settled(Value::Null));
    assert!(settled(json!({ "state": "compacted", "beforeTokens": 9_000, "afterTokens": 900 })));
    assert!(!settled(json!({ "state": "compacting" })));
    assert!(!settled(json!({ "state": "compaction-failed", "error": "x" })));
    // An unreadable state is settled, never an in-flight phase.
    assert!(settled(json!({ "state": "wat" })));
}

/// the legacy thread.state.changed marker counts only when it says compacted
#[test]
fn the_legacy_marker_counts_only_when_it_says_compacted() {
    let legacy = |payload| activity("thread.state.changed", payload);
    assert!(settled(legacy(json!({ "state": "compacted" }))));
    assert!(!settled(legacy(json!({ "state": "running" }))));
    assert!(!settled(legacy(json!({}))));
    assert!(is_compaction_activity(&legacy(json!({ "state": "compacted" }))));
    assert!(!is_compaction_activity(&legacy(json!({ "state": "idle" }))));
}

/// a subagent's own compaction is not the conversation's: agentId on the row or on its payload
#[test]
fn a_subagents_own_compaction_is_not_the_conversations() {
    let on_row = owned("sub-1", activity("context-compaction", json!({ "state": "compacted" })));
    let on_payload = activity("context-compaction", json!({ "state": "compacted", "agentId": "sub-1" }));
    let legacy = activity("thread.state.changed", json!({ "state": "compacted", "agentId": "sub-1" }));
    for row in [on_row, on_payload, legacy] {
        assert!(is_compaction_activity(&row), "still a compaction marker");
        assert!(is_agent_owned_activity(&row));
        assert!(!is_conversation_compaction_activity(&row));
        assert!(!settled(row));
    }
}

/// a blank or non-string agentId owns nothing — the UI's quiet-timeline rule
#[test]
fn a_blank_or_non_string_agent_id_owns_nothing() {
    for row in [
        owned("", activity("context-compaction", json!({ "state": "compacted" }))),
        owned("   ", activity("context-compaction", json!({ "state": "compacted" }))),
        activity("context-compaction", json!({ "state": "compacted", "agentId": "  " })),
        activity("context-compaction", json!({ "state": "compacted", "agentId": 7 })),
    ] {
        assert!(!is_agent_owned_activity(&row));
        assert!(settled(row));
    }
}

/// every phase of the conversation's own marker is a conversation compaction; only compacted is settled
#[test]
fn every_phase_is_a_conversation_compaction_only_compacted_is_settled() {
    for (state, is_settled) in [("compacting", false), ("compacted", true), ("compaction-failed", false)] {
        let row = activity("context-compaction", json!({ "state": state }));
        assert!(is_conversation_compaction_activity(&row));
        assert_eq!(compaction_marker_state(&row).as_str(), state);
        assert_eq!(settled(row), is_settled);
    }
}

/// a message is never a compaction marker, whatever it says or whoever owns it
#[test]
fn a_message_is_never_a_compaction_marker() {
    for (role, text) in [(ThreadMessageRole::User, "/compact"), (ThreadMessageRole::Assistant, "Context compacted")] {
        let message = ThreadMessageItem { turn_id: Some("t1".into()), ..ThreadMessageItem::new("m1", role, text, AT) };
        assert!(!is_settled_conversation_compaction(&message.into()));
    }
}

/// an activity of any other kind is not one, even with a compacted state
#[test]
fn an_activity_of_any_other_kind_is_not_one() {
    assert!(!settled(activity("tool.completed", json!({ "state": "compacted" }))));
    assert!(!is_compaction_activity(&activity("runtime.warning", json!({ "state": "compacted" }))));
}
