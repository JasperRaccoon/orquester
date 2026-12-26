//! Port of packages/api/src/agent-chat/lineage.test.ts
//!
//! Thread lineage (spec 2026-10-14 §6): the tolerant read, the fold's head, the snapshot round trip (old logs without lineage still
//! load), and the merge-back message both ways. Here and not beside `lineage.rs`: the round trip needs this crate's snapshot.
use super::fold_snapshot::{deserialize_fold_state, serialize_fold_state};
use orq_api_agent_chat_4::api_pkg::agent_chat::lineage::{
    ParsedMergeBackMessage, ThreadForkPoint, ThreadLineage, ThreadLineageRelation, build_merge_back_message, continuation_title, fork_title,
    parse_merge_back_message, parse_thread_lineage,
};
use orq_api_agent_chat_5::api_pkg::agent_chat::domain_events::{DomainEvent, ThreadCreatedPayload};
use orq_api_agent_chat_9::api_pkg::agent_chat::fold::fold_thread;
use orq_api_agent_chat_9::api_pkg::agent_chat::test_helpers::{created, created_payload, ev, reset};
use serde_json::{Value, json};

fn lineage() -> ThreadLineage {
    ThreadLineage {
        forked_from: Some(ThreadForkPoint { message_id: "msg-1".into(), turn_id: "turn-1".into(), origin: rt::Origin::new() }),
        ..ThreadLineage::new("parent-1", ThreadLineageRelation::Fork, "2026-10-14T00:00:00.000Z")
    }
}

fn lineage_json() -> Value {
    json!({
        "parentThreadId": "parent-1",
        "relation": "fork",
        "forkedFrom": { "messageId": "msg-1", "turnId": "turn-1" },
        "createdAt": "2026-10-14T00:00:00.000Z"
    })
}

/// `{ ...LINEAGE, ...extra }`.
fn with(extra: Value) -> Value {
    let mut value = lineage_json();
    rt::json::spread(value.as_object_mut().unwrap(), &extra);
    value
}

/// What `parse_thread_lineage` reads, as JSON; `null` for no lineage.
fn parsed(value: &Value) -> Value {
    parse_thread_lineage(value).map_or(Value::Null, |lineage| rt::json::to_value(&lineage))
}

// parseThreadLineage

/// reads a lineage field-wise
#[test]
fn reads_a_lineage_field_wise() {
    assert_eq!(parse_thread_lineage(&lineage_json()), Some(lineage()));
    assert_eq!(parsed(&lineage_json()), lineage_json());
    let delegated = json!({ "parentThreadId": "p", "relation": "delegate", "createdAt": "x" });
    assert_eq!(parsed(&delegated), delegated);
}

/// keeps a continuation's source agent and model, and drops a bad one on its own
#[test]
fn keeps_a_continuation_s_source_agent_and_model_and_drops_a_bad_one_on_its_own() {
    let continued = with(json!({ "sourceAgent": "claude", "sourceModel": "claude-opus-4-1" }));
    assert_eq!(parsed(&continued), continued);
    assert_eq!(parsed(&with(json!({ "sourceAgent": 7, "sourceModel": "x" }))), lineage_json(), "no model without an agent");
    assert_eq!(parsed(&with(json!({ "sourceAgent": "codex", "sourceModel": "" }))), with(json!({ "sourceAgent": "codex" })));
    assert_eq!(parsed(&with(json!({ "sourceAgent": "x".repeat(65) }))), lineage_json());
}

/// titles a continuation after its new agent
#[test]
fn titles_a_continuation_after_its_new_agent() {
    assert_eq!(continuation_title("Fix login", "Codex"), "Fix login (in Codex)");
    assert_eq!(continuation_title("Fix login (in Codex)", "Grok"), "Fix login (in Grok)");
    assert_eq!(continuation_title("Fix login (fork)", "Claude"), "Fix login (in Claude)");
    assert_eq!(continuation_title("  ", "Claude"), "Chat (in Claude)");
}

/// drops what does not read, and a bad fork point on its own
#[test]
fn drops_what_does_not_read_and_a_bad_fork_point_on_its_own() {
    for bad in [
        json!(null),
        json!("x"),
        json!([]),
        json!({}),
        json!({ "parentThreadId": "", "relation": "fork" }),
        json!({ "parentThreadId": "p", "relation": "adopt" }),
        json!({ "parentThreadId": " ", "relation": "fork" }),
    ] {
        assert_eq!(parse_thread_lineage(&bad), None, "{bad}");
    }
    assert_eq!(
        parsed(&json!({ "parentThreadId": "p", "relation": "fork", "forkedFrom": { "messageId": 3 }, "createdAt": 7 })),
        json!({ "parentThreadId": "p", "relation": "fork", "createdAt": "" })
    );
}

// lineage in the fold

/// reaches the head from thread.created, and survives a snapshot round trip
#[test]
fn reaches_the_head_from_thread_created_and_survives_a_snapshot_round_trip() {
    reset();
    let state = fold_thread([ev(ThreadCreatedPayload { lineage: Some(lineage()), ..created_payload() })]);
    assert_eq!(state.head.as_ref().unwrap().lineage, Some(lineage()));
    let restored = deserialize_fold_state(rt::json::parse(&rt::json::stringify(&serialize_fold_state(&state))).unwrap()).unwrap();
    assert_eq!(restored.head.as_ref().unwrap().lineage, Some(lineage()));
}

/// an old log without lineage folds to a head without one
#[test]
fn an_old_log_without_lineage_folds_to_a_head_without_one() {
    reset();
    let state = fold_thread([created()]);
    assert_eq!(state.head.as_ref().unwrap().lineage, None);
    assert!(deserialize_fold_state(rt::json::parse(&rt::json::stringify(&serialize_fold_state(&state))).unwrap()).is_some());
}

/// a lineage that does not read is no lineage, never an unreadable thread
#[test]
fn a_lineage_that_does_not_read_is_no_lineage_never_an_unreadable_thread() {
    reset();
    let mut event = rt::json::to_value(&created());
    event["payload"]["lineage"] = json!({ "relation": "weird" });
    let state = fold_thread([rt::json::from_value::<DomainEvent>(event).unwrap()]);
    assert_eq!(state.head.expect("a head").lineage, None);
}

// the merge-back message

/// round-trips the child's title, relation and result
#[test]
fn round_trips_the_child_s_title_relation_and_result() {
    let text = build_merge_back_message(
        "Try \"B\" \\ approach\nsecond line",
        ThreadLineageRelation::Fork,
        "  The answer is 42.\n\nDetails…  ",
    );
    assert!(text.starts_with("[Merged back from fork \"Try \\\"B\\\" \\\\ approach second line\"]\n"), "{text}");
    assert_eq!(
        parse_merge_back_message(&text),
        Some(ParsedMergeBackMessage {
            relation: ThreadLineageRelation::Fork,
            child_title: "Try \"B\" \\ approach second line".into(),
            body: "The answer is 42.\n\nDetails…".into(),
        })
    );
}

/// names a delegated task as such
#[test]
fn names_a_delegated_task_as_such() {
    let parsed = parse_merge_back_message(&build_merge_back_message("Task", ThreadLineageRelation::Delegate, "done")).unwrap();
    assert_eq!(parsed.relation, ThreadLineageRelation::Delegate);
    assert_eq!(parsed.body, "done");
}

/// is null for any other message
#[test]
fn is_null_for_any_other_message() {
    assert_eq!(parse_merge_back_message("hello"), None);
    assert_eq!(parse_merge_back_message("[Merged back from fork no quotes]\nx"), None);
}

/// titles a fork after its parent once
#[test]
fn titles_a_fork_after_its_parent_once() {
    assert_eq!(fork_title("Refactor"), "Refactor (fork)");
    assert_eq!(fork_title("Refactor (fork)"), "Refactor (fork)");
    assert_eq!(fork_title("  "), "Chat (fork)");
}

// opened chats and agent-created children (unified MCP design 2026-10-15 §4.1, §13 c)

/// reads `opened` and `agentCreated: true`; any other agentCreated value is dropped on its own
#[test]
fn reads_opened_and_agent_created_true_any_other_agent_created_value_is_dropped_on_its_own() {
    let mut opened = json!({ "parentThreadId": "p", "relation": "opened", "createdAt": "x", "delegationDepth": 1, "agentCreated": true });
    assert!(rt::json::deep_equal(&parsed(&opened), &opened));
    for bad in [json!(false), json!("true"), json!(1)] {
        opened["agentCreated"] = bad;
        assert_eq!(parsed(&opened), json!({ "parentThreadId": "p", "relation": "opened", "createdAt": "x", "delegationDepth": 1 }));
    }
}

/// an opened chat's merge-back message round-trips
#[test]
fn an_opened_chat_s_merge_back_message_round_trips() {
    let text = build_merge_back_message("Review", ThreadLineageRelation::Opened, "Done.");
    assert_eq!(
        parse_merge_back_message(&text),
        Some(ParsedMergeBackMessage { relation: ThreadLineageRelation::Opened, child_title: "Review".into(), body: "Done.".into() })
    );
}
