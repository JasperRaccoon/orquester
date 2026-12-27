//! What the builders put on disk (no TS test of its own).
use super::*;
use orq_api_agent_chat_13::api_pkg::agent_chat::ThreadDeletedPayload;
use rt::date::Date;

struct FixedClock;
impl Clock for FixedClock {
    fn now(&self) -> Date {
        Date::from_ms(0)
    }
    fn now_iso(&self) -> String {
        rt::date::iso(0)
    }
}

struct FixedIds;
impl IdGen for FixedIds {
    fn event_id(&self) -> String {
        "evt-1".to_owned()
    }
    fn message_id(&self, prefix: &str) -> String {
        format!("{prefix}1")
    }
    fn uuid(&self) -> String {
        "1".to_owned()
    }
}

/// With no options an event is stamped with the clock and names no command, no cause and no metadata; an option replaces its default.
#[test]
fn an_event_carries_its_defaults_or_what_the_caller_set() {
    let build = create_event_builder(Rc::new(FixedClock), Rc::new(FixedIds));
    let deleted = || ThreadDeletedPayload { deleted_at: "then".to_owned(), origin: rt::Origin::new() };
    let mut expected = json!({
        "eventId": "evt-1", "threadId": "t1", "type": "thread.deleted", "payload": { "deletedAt": "then" },
        "occurredAt": "1970-01-01T00:00:00.000Z", "commandId": null, "causationEventId": null, "metadata": {}, "seq": 0,
    });
    let plain = build.build("t1", deleted(), EventBuilderOptions::default());
    assert_eq!(serde_json::to_value(&plain).unwrap(), expected);

    let options = EventBuilderOptions {
        command_id: Some("c1".to_owned()),
        causation_event_id: Some("e0".to_owned()),
        occurred_at: Some("earlier".to_owned()),
        ..Default::default()
    };
    expected["commandId"] = "c1".into();
    expected["causationEventId"] = "e0".into();
    expected["occurredAt"] = "earlier".into();
    assert_eq!(serde_json::to_value(build.build("t1", deleted(), options)).unwrap(), expected);
}

/// The row that closes a request the host cancelled: its id, kind and words by request kind, its keys in the order TS writes them.
#[test]
fn a_cancelled_request_row_closes_the_request() {
    let row = |kind, turn_id: Option<&str>| {
        let input = CancelledRequestInput { request_id: "r1".to_owned(), kind, turn_id: turn_id.map(str::to_owned), created_at: "now".to_owned() };
        rt::json::stringify(&cancelled_request_activity(input))
    };
    assert_eq!(
        row(CancelledRequestKind::Approval, Some("turn-1")),
        r#"{"kind":"activity","id":"settle-cancel:r1","tone":"info","activityKind":"approval.resolved","summary":"Request cancelled","payload":{"requestId":"r1","decision":"cancel"},"turnId":"turn-1","createdAt":"now","updatedAt":"now"}"#
    );
    assert_eq!(
        row(CancelledRequestKind::Question, None),
        r#"{"kind":"activity","id":"settle-cancel:r1","tone":"info","activityKind":"user-input.resolved","summary":"Question cancelled","payload":{"requestId":"r1"},"turnId":null,"createdAt":"now","updatedAt":"now"}"#
    );
}
