//! Port of apps/daemon/src/agent-host/adapters/codex/child-routing.test.ts
//!
//! Collab-child notification routing.
//!
//! No capture spawns a child, so these drive the normaliser directly with synthetic child frames. The property under test: a
//! child must never touch the parent's turn, usage baseline or thread state, and an UNKNOWN child method is passed to
//! the parent rather than dropped ("two shipped bugs came from a catch-all").
use super::super::normalise::{CodexNormaliser, CodexNormaliserOptions, RuntimeEventDraft};
use super::super::test_support::{CHILD, PARENT, agent_message_item, command_item, notify, parent_normaliser, payload, turn, type_of, types};
use orq_adapter_codex_3::agent_host::adapters::codex::usage::{CodexUsageTracker, CompleteTurnOptions};
use orq_api_agent_chat_13::api_pkg::agent_chat::TurnTokenUsageStatus;
use serde_json::{Value, json};
use std::rc::Rc;

fn usage_notification(thread_id: &str, turn_id: &str, total: i64) -> Value {
    let breakdown = |tokens: i64| {
        json!({
            "totalTokens": tokens, "inputTokens": tokens, "cachedInputTokens": 0, "cacheWriteInputTokens": 0, "outputTokens": 0,
            "reasoningOutputTokens": 0,
        })
    };
    json!({
        "threadId": thread_id, "turnId": turn_id,
        "tokenUsage": { "total": breakdown(total), "last": breakdown(1), "modelContextWindow": 258_400 },
    })
}

fn start_item(thread_id: &str, turn_id: &str, item: Value) -> Value {
    json!({ "item": item, "threadId": thread_id, "turnId": turn_id, "startedAtMs": 0 })
}

fn message(id: &str) -> Value {
    agent_message_item(id, "", Some("commentary"))
}

fn settle(normaliser: &CodexNormaliser, turn_id: &str) -> Vec<RuntimeEventDraft> {
    notify(normaliser, "turn/completed", &json!({ "threadId": PARENT, "turn": turn(turn_id, "completed") }))
}

/// `[itemId, status]` of each completed item.
fn completed(events: &[RuntimeEventDraft]) -> Value {
    events.iter().filter(|event| type_of(event) == "item.completed").map(|event| json!([event.item_id, payload(event)["status"]])).collect()
}

/// "a child's turn/completed does not settle the parent's live turn"
#[test]
fn a_childs_completion_does_not_settle_the_parent() {
    let normaliser = parent_normaliser();
    notify(&normaliser, "turn/started", &json!({ "threadId": PARENT, "turn": turn("parent-turn", "inProgress") }));
    let events = notify(&normaliser, "turn/completed", &json!({ "threadId": CHILD, "turn": turn("child-turn", "completed") }));
    assert!(!types(&events).contains(&"turn.completed".to_owned()), "a child completing must not emit the parent's turn.completed");
    assert!(!normaliser.has_settled("parent-turn"));
}

/// "a child's token usage does not reset the parent's baseline"
#[test]
fn a_childs_usage_stays_out_of_the_parents() {
    let usage = Rc::new(CodexUsageTracker::new());
    let normaliser = CodexNormaliser::new(CodexNormaliserOptions {
        usage: usage.clone(),
        own_thread_id: Some(Rc::new(|| Some(PARENT.to_owned()))),
        goals: None,
    });
    let used = |thread_id: &str, turn_id: &str, total: i64| {
        notify(&normaliser, "thread/tokenUsage/updated", &usage_notification(thread_id, turn_id, total));
    };
    notify(&normaliser, "turn/started", &json!({ "threadId": PARENT, "turn": turn("parent-turn", "inProgress") }));
    used(PARENT, "parent-turn", 100);
    // The child burns a lot of tokens on its own thread.
    used(CHILD, "child-turn", 99_999);
    assert_eq!(usage.thread_usage().total_processed_tokens, Some(100), "the child's usage never replaces the parent's running total");
    used(PARENT, "parent-turn", 150);
    let settled = usage.complete_turn("parent-turn", CompleteTurnOptions::default());
    assert_eq!(settled.usage_status, TurnTokenUsageStatus::Complete);
    assert_eq!(settled.input_tokens, Some(150), "the child's 99999 never entered the parent's ledger");
}

/// "a child's thread/compacted does not rewrite the parent's thread state"
#[test]
fn a_childs_compaction_is_dropped() {
    assert!(notify(&parent_normaliser(), "thread/compacted", &json!({ "threadId": CHILD })).is_empty(), "not folded onto the parent");
}

/// "a child's own goal never becomes the parent's "
#[test]
fn a_childs_goal_never_becomes_the_parents() {
    // Collab children get the goal tools too (only review subagents do not), and a tool-set goal is announced on the CHILD's thread id.
    let normaliser = parent_normaliser();
    let goal = |thread_id: &str, objective: &str| {
        json!({
            "threadId": thread_id, "objective": objective, "status": "active", "tokenBudget": null, "tokensUsed": 0, "timeUsedSeconds": 0,
            "createdAt": 1_789_950_000, "updatedAt": 1_789_950_000,
        })
    };
    let childs = json!({ "threadId": CHILD, "turnId": "child-turn", "goal": goal(CHILD, "the child's own objective") });
    assert!(notify(&normaliser, "thread/goal/updated", &childs).is_empty());
    assert!(notify(&normaliser, "thread/goal/cleared", &json!({ "threadId": CHILD })).is_empty());
    // …and the parent's goal is still unset: its first update is `set`.
    let own = json!({ "threadId": PARENT, "turnId": null, "goal": goal(PARENT, "the parent's objective") });
    let events = notify(&normaliser, "thread/goal/updated", &own);
    assert_eq!(payload(&events[0])["change"], "set");
}

/// "a child's thread/started does not emit a second thread.started"
#[test]
fn a_childs_thread_start_is_dropped() {
    assert!(notify(&parent_normaliser(), "thread/started", &json!({ "thread": { "id": CHILD } })).is_empty());
}

/// "an unknown child method still reaches the parent and is surfaced"
#[test]
fn an_unknown_child_method_is_surfaced() {
    let events = notify(&parent_normaliser(), "some/futureNotification", &json!({ "threadId": CHILD }));
    assert_eq!(types(&events), ["runtime.warning"], "surfaced, never silently dropped");
}

/// "a warning about an unknown event never carries the secrets the event holds"
#[test]
fn a_warning_never_carries_the_events_secrets() {
    let normaliser = parent_normaliser();
    let secret = json!({ "env": { "PLAIN": "orq-secret-1" }, "accessToken": "orq-secret-2", "header": "Bearer orq-secret-3" });
    let masked = json!({ "env": { "PLAIN": "[redacted]" }, "accessToken": "[redacted]", "header": "Bearer [redacted]" });
    let unknown = notify(&normaliser, "some/futureNotification", &secret);
    let expected = json!({ "message": "Unrecognised codex notification: some/futureNotification", "detail": masked });
    assert_eq!(payload(&unknown[0]), expected);
    let goal = notify(&normaliser, "thread/goal/updated", &json!({ "threadId": PARENT, "turnId": null, "goal": secret }));
    assert_eq!(payload(&goal[0]), json!({ "message": "Unrecognised codex goal", "detail": masked }));
    let config = notify(&normaliser, "configWarning", &json!({ "summary": "Bad config", "details": "Bearer orq-secret-4" }));
    assert_eq!(payload(&config[0]), json!({ "message": "Bad config", "detail": "Bearer [redacted]" }));
}

/// "a settling turn does not reap a DIFFERENT turn's items"
#[test]
fn a_settling_turn_reaps_only_its_items() {
    let normaliser = parent_normaliser();
    notify(&normaliser, "item/started", &start_item(PARENT, "t1", command_item("call_1", "inProgress", None)));
    notify(&normaliser, "item/started", &start_item(PARENT, "t2", command_item("call_2", "inProgress", None)));
    assert_eq!(completed(&settle(&normaliser, "t1")), json!([["call_1", "completed"]]));
    assert_eq!(completed(&settle(&normaliser, "t2")), json!([["call_2", "completed"]]));
}

/// "any new item of the turn closes it — a tool call too"
#[test]
fn any_new_item_closes_an_abandoned_message() {
    let normaliser = parent_normaliser();
    notify(&normaliser, "item/started", &start_item(PARENT, "t1", message("msg_a")));
    let events = notify(&normaliser, "item/started", &start_item(PARENT, "t1", command_item("call_1", "inProgress", None)));
    let rows: Value = events.iter().map(|event| json!([type_of(event), event.item_id])).collect();
    assert_eq!(rows, json!([["item.completed", "msg_a"], ["item.started", "call_1"]]));
}

/// "leaves another turn's message to that turn's own settle"
#[test]
fn leaves_another_turns_message() {
    let normaliser = parent_normaliser();
    notify(&normaliser, "item/started", &start_item(PARENT, "t1", message("msg_a")));
    let events = notify(&normaliser, "item/started", &start_item(PARENT, "t2", message("msg_b")));
    assert_eq!(types(&events), ["item.started"]);
}

/// "a repeated item/started for the same message closes nothing"
#[test]
fn a_repeated_start_closes_nothing() {
    let normaliser = parent_normaliser();
    notify(&normaliser, "item/started", &start_item(PARENT, "t1", message("msg_a")));
    let events = notify(&normaliser, "item/started", &start_item(PARENT, "t1", message("msg_a")));
    assert_eq!(types(&events), ["item.started"]);
}

/// "a collab child's item never closes the parent's message"
#[test]
fn a_childs_item_never_closes_the_parents_message() {
    let normaliser = parent_normaliser();
    notify(&normaliser, "item/started", &start_item(PARENT, "t1", message("msg_a")));
    let events = notify(&normaliser, "item/started", &start_item(CHILD, "t1", message("msg_child")));
    assert!(!types(&events).contains(&"item.completed".to_owned()), "a child's traffic is task rows, never the parent's items");
}
