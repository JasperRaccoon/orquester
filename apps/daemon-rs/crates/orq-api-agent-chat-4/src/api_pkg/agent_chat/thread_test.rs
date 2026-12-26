//! The wire shapes serde alone would not give (no TS counterpart: `thread.ts` has no tests).
use super::*;
use crate::api_pkg::agent_chat::lineage::ForkSessionRequest;

fn round_trip<T: DeserializeOwned + Serialize>(text: &str) -> T {
    let value: T = rt::json::parse_as(text).unwrap();
    assert_eq!(rt::json::stringify(&value), text);
    value
}

/// Items carry `kind` first, keep their payload whole, and are told apart by it.
#[test]
fn items_round_trip_by_kind() {
    let items: Vec<ThreadItem> = round_trip(concat!(
        r#"[{"kind":"message","id":"m1","role":"user","text":"hi","attachments":[{"type":"file","id":"f","name":"n","sizeBytes":3}],"turnId":null,"#,
        r#""interactionMode":"plan","sentBy":"from-the-future","streaming":false,"createdAt":"a","updatedAt":"b"},"#,
        r#"{"kind":"activity","id":"a1","tone":"tool","activityKind":"tool.started","summary":"s","payload":{"z":1.5,"a":[null,2]},"turnId":"t1","#,
        r#""status":"inProgress","createdAt":"a","updatedAt":"b"}]"#
    ));
    assert_eq!(items[0].as_message().unwrap().sent_by, Some(ThreadMessageSentBy::Other("from-the-future".into())));
    assert_eq!(items[1].as_activity().unwrap().status, Some(RuntimeItemStatus::InProgress));
    assert!(items[1].clone().ptr_eq(&items[1]));
}

/// A field a newer or older host wrote oddly reads as absent; the row survives.
#[test]
fn an_odd_optional_field_does_not_lose_the_record() {
    let item: ThreadItem = rt::json::parse_as(r#"{"kind":"message","id":"m","role":"assistant","messageKind":"x","attachments":[7],"later":1}"#).unwrap();
    let expected = ThreadMessageItem { attachments: Some(vec![]), ..ThreadMessageItem::new("m", ThreadMessageRole::Assistant, "", "") };
    assert_eq!(item, expected.into());
    let marker: ContinueAfterRestart = rt::json::parse_as(r#"{"turnId":"t","revival":"yes","markedAt":4,"stoppedWork":[{"name":"n","kind":"subagent"},3]}"#).unwrap();
    assert_eq!(rt::json::stringify(&marker), r#"{"turnId":"t","stoppedWork":[{"name":"n","kind":"subagent"}]}"#);
}

/// Unchanged (absent) and cleared (null) stay apart in a binding patch, and in a fork's flat request.
#[test]
fn absent_and_null_stay_apart() {
    let patch: ProviderSessionBindingPatch = round_trip(r#"{"adapterKey":null,"resumeCursor":null}"#);
    assert_eq!((patch.adapter_key, patch.resume_cursor, patch.provider_thread_id), (Some(None), Some(Value::Null), None));
    let fork: ForkSessionRequest = round_trip(r#"{"messageId":"m","role":"user","agentCreated":true,"profileId":null}"#);
    assert_eq!((fork.message_id.as_deref(), &fork.profile_id), (Some("m"), &Some(None)));
}
