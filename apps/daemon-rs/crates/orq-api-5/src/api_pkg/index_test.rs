//! The shapes `packages/api/src/index.ts` only casts: a missing field is no error.

use super::EventMessage;
use rt::json::parse_as;
use serde_json::Value;

#[test]
fn an_event_whose_payload_was_undefined_is_still_read() {
    let event: EventMessage = parse_as(r#"{"id":"e1","channel":"sessions","type":"sessions.changed","createdAt":"2026-01-01T00:00:00.000Z"}"#).unwrap();
    assert_eq!((event.id.as_str(), event.channel.as_str(), event.r#type.as_str()), ("e1", "sessions", "sessions.changed"));
    assert_eq!(event.payload, Value::Null);
}
