//! What coalesce.test.ts leaves to its callers' tests: the live run, and a whole event on its way out.
use super::{coalesce_tool_updates, slim_activity_event};
use orq_api_agent_chat_13::api_pkg::agent_chat::{DomainEvent, DomainEventBase, ThreadActivityAppendedPayload, ThreadActivityItem};
use serde_json::{Value, json};
use std::borrow::Cow;
use std::rc::Rc;

fn update(id: &str, turn_id: Value, payload: Value) -> Rc<ThreadActivityItem> {
    let row = json!({
        "id": id, "tone": "tool", "activityKind": "tool.updated", "summary": id, "payload": payload, "turnId": turn_id, "newerField": 1
    });
    Rc::new(serde_json::from_value(row).unwrap())
}

#[test]
fn a_run_keeps_the_latest_update_of_a_call_per_turn_and_every_anonymous_one() {
    let kept = coalesce_tool_updates(&[
        update("a1", "t1".into(), json!({ "toolUseId": "a" })),
        update("anonymous-1", "t1".into(), json!({ "title": "Read" })),
        update("blank-id", "t1".into(), json!({ "toolUseId": "  ", "data": { "toolUseId": "a" } })),
        update("other-turn", "t2".into(), json!({ "toolUseId": "a" })),
        update("anonymous-2", "t1".into(), json!({ "title": "Read" })),
        update("a2", "t1".into(), json!({ "toolUseId": " a " })),
        update("no-turn", Value::Null, json!({ "toolUseId": "a" })),
    ]);
    let ids: Vec<_> = kept.iter().map(|row| row.id.as_str()).collect();
    assert_eq!(ids, ["anonymous-1", "other-turn", "anonymous-2", "a2", "no-turn"]);
}

#[test]
fn an_event_loses_only_its_rows_long_text_on_the_way_out() {
    let event = |payload: Value| {
        let base = DomainEventBase { seq: 7, event_id: "e7".into(), thread_id: "th".into(), ..Default::default() };
        DomainEvent::new(base, ThreadActivityAppendedPayload { activity: update("a", "t1".into(), payload), origin: rt::Origin::new() })
    };
    let small = event(json!({ "toolUseId": "a", "detail": "ok" }));
    assert!(matches!(slim_activity_event(&small), Cow::Borrowed(same) if std::ptr::eq(same, &small)));

    let big = event(json!({ "toolUseId": "a", "detail": "x".repeat(100_000) }));
    let slimmed = slim_activity_event(&big);
    let (mut before, mut after) = (rt::json::to_value(&big), rt::json::to_value(&*slimmed));
    let payload = after["payload"]["activity"]["payload"].take();
    assert_eq!(payload["truncated"], true);
    assert!(payload["detail"].as_str().unwrap().len() < 100_000);
    before["payload"]["activity"]["payload"].take();
    assert_eq!(rt::json::stringify(&after), rt::json::stringify(&before));
}
