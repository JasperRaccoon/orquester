//! The kit checks itself: a turn through the real orchestrator onto the fakes, a replaced method reaching the replaced one, and a restart on the same
//! store. The orchestrator's own tests, ported from its TS files, run on this kit.
use super::*;
use crate::agent_host::orchestration::testing::{ScriptedCallKind, ScriptedFailure};
use orq_agent_host_1::agent_host::services::{EventByteRange, EventCursor, ThreadStore};
use orq_api_agent_chat_13::api_pkg::agent_chat::AgentChatCommandName;

fn turn(command_id: &str) -> serde_json::Value {
    json!({ "commandId": command_id, "messageId": format!("m-{command_id}"), "input": "Hello" })
}

fn kinds(host: &TestHost) -> Vec<ScriptedCallKind> {
    host.adapter.calls.borrow().iter().map(|call| call.kind).collect()
}

#[rt::test]
async fn a_turn_starts_a_session_sends_and_lands_in_the_store_as_it_is_published() {
    let host = create_test_host(TestHostOptions::default());
    let thread_id = host.create_thread(TestThreadInput::default()).await.unwrap();
    host.orchestrator.command(&thread_id, AgentChatCommandName::Turn, turn("c1")).await.unwrap();
    host.settle().await.unwrap();
    assert_eq!(kinds(&host), [ScriptedCallKind::StartSession, ScriptedCallKind::SendTurn]);
    assert_eq!(host.adapter.last_start().unwrap().home.path, "/tmp/home/acc1");
    assert_eq!(host.adapter.last_turn().unwrap().input, "Hello");
    let log = host.store.read_all(&thread_id).await.unwrap().events;
    let published = host.published.borrow().clone();
    assert!(!published.is_empty() && log.ends_with(&published));
    assert!(host.store.receipts.borrow().contains_key("c1"));
    host.stop().await.unwrap();

    // The same store under the next host: the thread is there.
    let next = create_test_host(TestHostOptions { store: Some(host.store.clone()), ..Default::default() });
    next.orchestrator.reconcile().await;
    assert_eq!(next.store.last_seq(&thread_id).await.unwrap(), next.store.logs.borrow()[&thread_id].len() as i64);
    next.stop().await.unwrap();
}

#[rt::test]
async fn an_override_reaches_the_replaced_method_and_a_planted_failure_fails_once() {
    let host = create_test_host(TestHostOptions::default());
    let sent = Rc::new(RefCell::new(vec![]));
    let (original, seen) = (host.adapter.original(), sent.clone());
    host.adapter.overrides.send_turn.set(Rc::new(move |input| {
        seen.borrow_mut().push(input.input.clone());
        original.send_turn(input)
    }));
    let thread_id = host.create_thread(TestThreadInput::default()).await.unwrap();
    host.adapter.fail_next(ScriptedFailure::SendTurn, Error::new("no"));
    let _ = host.orchestrator.command(&thread_id, AgentChatCommandName::Turn, turn("c1")).await;
    assert!(host.adapter.turn_ids.borrow().is_empty());
    host.orchestrator.command(&thread_id, AgentChatCommandName::Turn, turn("c2")).await.unwrap();
    assert_eq!(*sent.borrow(), ["Hello", "Hello"]);
    assert_eq!(*host.adapter.turn_ids.borrow(), ["turn-1"]);
    host.stop().await.unwrap();
}

#[rt::test]
async fn the_fake_stores_cursors_follow_the_real_stores_rules() {
    let host = create_test_host(TestHostOptions::default());
    let thread_id = host.create_thread(TestThreadInput::default()).await.unwrap();
    let store = host.store.clone();
    let length = store.last_seq(&thread_id).await.unwrap();
    let read = async |byte_offset, after_seq| store.read_events_from(&thread_id, EventCursor { byte_offset, after_seq }).await.unwrap();
    assert_eq!(read(0, 0).await.events.len() as i64, length);
    assert!(read(0, 1).await.mismatch && read(7, 0).await.mismatch);
    assert!(!read(length * 1000, length).await.mismatch);
    let refused = store.read_event_range(&thread_id, EventByteRange { from_byte: 2, to_byte: 1 }).await.unwrap_err();
    assert_eq!(refused.message(), "agent-chat: unusable byte range [2, 1)");
    store.truncate_at(&thread_id, 0);
    assert!(read(0, 0).await.mismatch);
    assert!(store.read_all(&thread_id).await.unwrap().truncated);
    host.stop().await.unwrap();
}
