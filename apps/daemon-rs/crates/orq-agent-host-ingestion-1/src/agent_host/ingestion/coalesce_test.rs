//! Port of apps/daemon/src/agent-host/ingestion/coalesce.test.ts
use super::project_snapshot_activities;
use orq_api_agent_chat_13::api_pkg::agent_chat::{ThreadActivityItem, ThreadActivityTone};
use serde_json::{Value, json};
use std::rc::Rc;

fn activity_in(id: &str, activity_kind: &str, payload: Value, turn_id: Option<&str>) -> Rc<ThreadActivityItem> {
    Rc::new(ThreadActivityItem {
        summary: id.to_owned(),
        turn_id: turn_id.map(str::to_owned),
        ..ThreadActivityItem::new(id, ThreadActivityTone::Tool, activity_kind, payload, "2026-09-21T10:00:00.000Z")
    })
}

fn activity(id: &str, activity_kind: &str, payload: Value) -> Rc<ThreadActivityItem> {
    activity_in(id, activity_kind, payload, Some("turn-1"))
}

fn ids(rows: &[Rc<ThreadActivityItem>]) -> Vec<&str> {
    rows.iter().map(|row| row.id.as_str()).collect()
}

/// stable nested tool-call identity: reads a nested data.toolUseId too
#[test]
fn reads_a_nested_data_tool_use_id_too() {
    let rows = project_snapshot_activities(&[
        activity("update", "tool.updated", json!({ "data": { "toolUseId": "n1" } })),
        activity("complete", "tool.completed", json!({ "data": { "toolUseId": "n1" } })),
    ]);
    assert_eq!(ids(&rows), ["complete"]);
}

/// stable nested tool-call identity: reads a toolCallId where there is no toolUseId
#[test]
fn reads_a_tool_call_id_where_there_is_no_tool_use_id() {
    let rows = project_snapshot_activities(&[
        activity("u1", "tool.updated", json!({ "toolCallId": "c1" })),
        activity("u2", "tool.updated", json!({ "data": { "toolCallId": "c2" } })),
        activity("d1", "tool.completed", json!({ "toolCallId": "c1" })),
        activity("d2", "tool.completed", json!({ "data": { "toolCallId": "c2" } })),
    ]);
    assert_eq!(ids(&rows), ["d1", "d2"]);
}

/// snapshot tool updates: drops an update a LATER completion in the same turn supersedes
#[test]
fn drops_an_update_a_later_completion_supersedes() {
    let kept = project_snapshot_activities(&[
        activity("u1", "tool.updated", json!({ "toolUseId": "c1" })),
        activity("d1", "tool.completed", json!({ "toolUseId": "c1" })),
        activity("u2", "tool.updated", json!({ "toolUseId": "c1" })),
        activity("d2", "tool.completed", json!({ "toolUseId": "c1" })),
        activity("u3", "tool.updated", json!({ "toolUseId": "c1" })),
    ]);
    // u3 belongs to a later call reusing the id and is still in flight.
    assert_eq!(ids(&kept), ["d1", "d2", "u3"]);
}

/// snapshot tool updates: does not drop across turns
#[test]
fn does_not_drop_across_turns() {
    let kept = project_snapshot_activities(&[
        activity_in("u1", "tool.updated", json!({ "toolUseId": "c1" }), Some("turn-1")),
        activity_in("d1", "tool.completed", json!({ "toolUseId": "c1" }), Some("turn-2")),
    ]);
    assert_eq!(kept.len(), 2);
}

/// snapshot tool updates: falls back to the itemType/label/detail triple, normalising a trailing 'complete'
#[test]
fn falls_back_to_the_item_type_label_detail_triple() {
    let update = activity("u1", "tool.updated", json!({ "itemType": "command_execution", "title": "Run tests", "detail": "pnpm test" }));
    let completion =
        activity("d1", "tool.completed", json!({ "itemType": "command_execution", "title": "Run tests completed", "detail": "pnpm test" }));
    assert_eq!(ids(&project_snapshot_activities(&[update, completion])), ["d1"]);
}

/// snapshot context usage: keeps only the newest resolvable row per turn
#[test]
fn keeps_only_the_newest_resolvable_row_per_turn() {
    let kept = project_snapshot_activities(&[
        activity_in("c1", "context-window.updated", json!({ "usedTokens": 10 }), Some("turn-1")),
        activity_in("c2", "context-window.updated", json!({ "usedTokens": 20 }), Some("turn-1")),
        activity_in("c3", "context-window.updated", json!({ "usedTokens": 30 }), Some("turn-2")),
        activity_in("t1", "tool.started", json!({}), Some("turn-1")),
    ]);
    assert_eq!(ids(&kept), ["c2", "c3", "t1"]);
}

/// snapshot context usage: a malformed row passes through and never shadows a valid earlier one
#[test]
fn a_malformed_row_passes_through_and_never_shadows() {
    let kept = project_snapshot_activities(&[
        activity("c1", "context-window.updated", json!({ "usedTokens": 10 })),
        activity("c2", "context-window.updated", json!({ "usedTokens": "nope" })),
    ]);
    assert_eq!(ids(&kept), ["c1", "c2"]);
}
