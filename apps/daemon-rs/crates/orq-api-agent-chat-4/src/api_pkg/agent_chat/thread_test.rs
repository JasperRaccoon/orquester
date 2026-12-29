//! The wire shapes serde alone would not give (no TS counterpart: `thread.ts` has no tests).
use super::*;
use crate::api_pkg::agent_chat::lineage::ForkSessionRequest;
use serde::de::DeserializeOwned;
use serde_json::json;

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

/// A field a newer or older host wrote oddly reads as absent; the row survives, and is passed on as it came.
#[test]
fn an_odd_optional_field_does_not_lose_the_record() {
    let item: ThreadItem = round_trip(r#"{"kind":"message","id":"m","role":"assistant","messageKind":"x","attachments":[7],"agentId":null,"later":1}"#);
    let message = item.as_message().unwrap();
    assert_eq!((message.role, message.message_kind, message.text.as_str()), (ThreadMessageRole::Assistant, Some(ThreadMessageKind::Unknown("x")), ""));
    // The fold's `{ ...item, text }`: only the text changes.
    let grown = ThreadMessageItem { text: "hi".into(), ..(**message).clone() };
    assert_eq!(rt::json::stringify(&grown), r#"{"kind":"message","id":"m","role":"assistant","messageKind":"x","attachments":[7],"agentId":null,"later":1,"text":"hi"}"#);
    let marker: ContinueAfterRestart = round_trip(r#"{"turnId":"t","revival":"yes","markedAt":4,"stoppedWork":[{"name":"n","kind":"subagent"},3]}"#);
    assert_eq!((marker.revival, &marker.marked_at, marker.stopped_work.map(|work| work.len())), (false, &None, Some(1)));
}

/// Unchanged (absent) and cleared (null) stay apart in a binding patch, and in a fork's flat request.
#[test]
fn absent_and_null_stay_apart() {
    let patch: ProviderSessionBindingPatch = round_trip(r#"{"adapterKey":null,"resumeCursor":null}"#);
    assert_eq!((patch.adapter_key, patch.resume_cursor, patch.provider_thread_id), (Some(None), Some(Value::Null), None));
    let fork: ForkSessionRequest = round_trip(r#"{"messageId":"m","role":"user","agentCreated":true,"profileId":null}"#);
    assert_eq!((fork.target.message_id.as_deref(), &fork.profile_id), (Some("m"), &Some(None)));
}

/// A whole snapshot survives fields that are missing, of another shape, or spelled by another build: TS only casts it.
#[test]
fn a_snapshot_survives_missing_and_odd_fields() {
    let head = r#"{"id":"t","adapter":"claude","runtimeMode":"auto","home":7,"session":{"status":"parked","providerThreadId":null,"lastError":3},"turnCount":"x","lineage":{"parentThreadId":"p","relation":"fork","delegationDepth":"deep","agentCreated":"yes","forkedFrom":{"messageId":"m"}},"continueAfterRestart":{"turnId":"u","crashAttempt":2.0}}"#;
    let text = format!(
        "{{\"head\":{head},{}",
        concat!(
            r#""items":[{"kind":"activity","tone":"loud","activityKind":"k","payload":1},{"kind":"from-the-future","id":"x"},"#,
            r#"{"kind":"message","id":"m","role":"narrator","streaming":"no"}],"#,
            r#""turns":[{"turnId":"u","state":"paused","turnCount":1.0,"stopReason":4,"causedBy":{"threadId":"c"}},9],"#,
            r#""checkpoints":[{"status":"odd","files":[{"path":"a"},null]}],"#,
            r#""pending":{"approvals":[{"requestId":"r","requestKind":"new","options":[{"decision":"accept"},{"decision":"new"}]}]},"#,
            r#""roster":[{"id":"a","kind":"new","status":"new","usage":{"totalTokens":"many"},"phases":null}],"goal":5,"history":{"hasOlder":true}}"#
        )
    );
    let snapshot: ThreadSnapshotPayload = rt::json::parse_as(&text).unwrap();
    let as_js_writes_it = rt::json::stringify(&rt::json::parse(&text).unwrap());
    assert_eq!(rt::json::stringify(&snapshot), as_js_writes_it);

    let head = &snapshot.head;
    assert_eq!((head.session.status, &head.session.last_error, head.turn_count), (ThreadSessionStatus::Unknown("parked"), &None, 0));
    let lineage = head.lineage.as_ref().unwrap();
    assert_eq!((lineage.parent_thread_id.as_str(), lineage.delegation_depth, lineage.agent_created), ("p", None, false));
    assert_eq!(head.continue_after_restart.as_ref().unwrap().crash_attempt, Some(2));

    assert_eq!(snapshot.items.len(), 2, "only the row of no known kind is left out");
    assert_eq!(snapshot.items[0].as_activity().unwrap().tone, ThreadActivityTone::Unknown("loud"));
    let message = snapshot.items[1].as_message().unwrap();
    assert_eq!((message.role, message.streaming), (ThreadMessageRole::Unknown("narrator"), false));

    let [turn] = snapshot.turns.as_slice() else { panic!("one turn") };
    assert!(!turn.state.is_settled(), "a state TS does not know is not settled");
    assert_eq!((turn.turn_count, &turn.stop_reason, turn.caused_by.as_ref().unwrap().hop), (Some(1), &None, 0));
    assert_eq!((snapshot.checkpoints[0].status, snapshot.checkpoints[0].files.len()), (CheckpointStatus::Unknown("odd"), 1));
    assert_eq!(snapshot.pending.approvals[0].options.as_ref().unwrap().len(), 2);
    let agent = &snapshot.roster[0];
    assert!(!ACTIVE_SUBAGENT_STATUSES.contains(&agent.status) && !TERMINAL_SUBAGENT_STATUSES.contains(&agent.status));
    assert_eq!((agent.usage.as_ref().unwrap().total_tokens, snapshot.seq, &snapshot.goal), (0, 0, &None));
    assert!(snapshot.history.unwrap().has_older);
}

/// The permission mode is never guessed: one this build does not know stays as it came, and a head without one does not read.
#[test]
fn a_heads_runtime_mode_is_never_guessed() {
    let head = |mode: Value| rt::json::from_value::<ThreadHead>(json!({ "adapter": "claude", "runtimeMode": mode, "session": {} }));
    for mode in ["auto", "wider-than-ever"] {
        assert_eq!(rt::json::to_value(&head(mode.into()).unwrap())["runtimeMode"], mode);
    }
    assert!(head(Value::Null).is_err());
}
