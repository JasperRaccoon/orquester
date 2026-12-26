//! Port of apps/daemon/src/agent-host/orchestration/session-binding.test.ts
//!
//! The resume cursor is structurally unloseable (spec §3.3, §4.1).
//!
//! The regression these guard: a `thread.session-set` carrying `{status:"ready", activeTurnId:null}` replaced the head's session block whole and took the
//! cursor with it. After the next drain-restart the orchestrator started a FRESH provider session and the conversation's context was gone. The fold now
//! carries the cursor forward, but these tests deliberately defeat that carry-forward (they strip the cursor from the head AND from every event in the
//! log), so that what is asserted is the binding alone.
use crate::kit::{always, calls, command, head_of, resume, turn};
use orq_agent_host_2::agent_host::orchestration::testing::{
    FakeThreadStore, ScriptedCallKind, TestHost, TestHostOptions, TestThreadInput, create_test_host,
};
use orq_api_agent_chat_13::api_pkg::agent_chat::{AgentChatCommandName, ContinueAfterRestart, DomainEventBody};
use serde_json::{Value, json};
use std::rc::Rc;

/// Rewrite the thread exactly as a bundle without the fold's carry-forward left it: no cursor on the head, and none in any `thread.session-set` it wrote.
fn strip_cursor_from_event_sourced_state(store: &FakeThreadStore, thread_id: &str) {
    store.heads.borrow_mut().get_mut(thread_id).expect("the head was persisted").session.resume_cursor = None;
    for event in store.logs.borrow_mut().get_mut(thread_id).into_iter().flatten() {
        let mut stripped = (**event).clone();
        if let DomainEventBody::ThreadSessionSet(payload) = &mut stripped.body {
            payload.session.resume_cursor = None;
            *event = Rc::new(stripped);
        }
    }
    // The fold snapshot (`state.json`) is a cache of the log: on a real disk the shortened lines move every byte offset and the store discards it; the
    // fake's fixed-width positions do not, so the fixture drops it explicitly.
    store.snapshots.borrow_mut().shift_remove(thread_id);
}

fn cursor_of(store: &FakeThreadStore, thread_id: &str) -> Option<Value> {
    store.bindings.borrow().get(thread_id).map(|binding| binding.resume_cursor.clone())
}

fn turn_1() -> Option<Value> {
    Some(json!({ "cursor": "turn-1" }))
}

/// A thread that ran one turn, so a cursor has been learned.
async fn thread_with_a_cursor(continuation_enabled: Option<bool>) -> (Rc<FakeThreadStore>, String, TestHost) {
    let first = create_test_host(TestHostOptions { continuation_enabled: continuation_enabled.and_then(always), ..Default::default() });
    let thread_id = first.create_thread(TestThreadInput::default()).await.unwrap();
    turn(&first, &thread_id, "work").await;
    assert_eq!(cursor_of(&first.store, &thread_id), turn_1(), "the turn's cursor reached the binding");
    (first.store.clone(), thread_id, first)
}

fn host_on(store: &Rc<FakeThreadStore>, continuation_enabled: Option<bool>) -> TestHost {
    let continuation_enabled = continuation_enabled.and_then(always);
    create_test_host(TestHostOptions { store: Some(store.clone()), continuation_enabled, ..Default::default() })
}

fn last_cursor(host: &TestHost) -> Option<Value> {
    host.adapter.last_start().expect("a session was started").resume_cursor
}

/// "a session-set that dropped the cursor still resumes — the binding carries it"
#[rt::test]
async fn a_session_set_that_dropped_the_cursor_still_resumes() {
    let (store, thread_id, first) = thread_with_a_cursor(None).await;
    first.stop().await.unwrap();
    strip_cursor_from_event_sourced_state(&store, &thread_id);
    assert_eq!(head_of(&store, &thread_id).session.resume_cursor, None);

    // A new host on the same store: lazy recovery (§4.1) starts the session.
    let next = host_on(&store, None);
    turn(&next, &thread_id, "again").await;

    assert_eq!(last_cursor(&next), turn_1(), "the restarted host resumed the SAME provider session");
    next.stop().await.unwrap();
}

/// "falls back to the head's cursor for a thread written before bindings existed (§8)"
#[rt::test]
async fn falls_back_to_the_heads_cursor() {
    let (store, thread_id, first) = thread_with_a_cursor(None).await;
    first.stop().await.unwrap();
    // The head keeps its cursor; the binding file is what a rollback removes.
    store.bindings.borrow_mut().shift_remove(&thread_id);

    let next = host_on(&store, None);
    turn(&next, &thread_id, "again").await;

    assert_eq!(last_cursor(&next), turn_1());
    next.stop().await.unwrap();
}

/// "a settle that names no cursor never rewrites the binding's"
#[rt::test]
async fn a_settle_that_names_no_cursor_never_rewrites_the_bindings() {
    let (store, thread_id, first) = thread_with_a_cursor(None).await;
    // Exactly the event that caused the incident: ready, no active turn, no cursor.
    command(&first, &thread_id, AgentChatCommandName::SessionStop, json!({})).await.unwrap();
    first.settle().await.unwrap();
    assert_eq!(cursor_of(&store, &thread_id), turn_1());
    first.stop().await.unwrap();
}

/// "the reconcile resumes from the binding when the head has no cursor at all"
#[rt::test]
async fn the_reconcile_resumes_from_the_binding() {
    let (store, thread_id, first) = thread_with_a_cursor(Some(true)).await;
    first.stop().await.unwrap();
    strip_cursor_from_event_sourced_state(&store, &thread_id);

    let next = host_on(&store, Some(true));
    next.orchestrator.reconcile().await;
    next.settle().await.unwrap();

    assert_eq!(calls(&next.adapter, ScriptedCallKind::SendTurn).len(), 1);
    assert_eq!(last_cursor(&next), turn_1());
    assert_eq!(head_of(&store, &thread_id).continue_after_restart, None);
    next.stop().await.unwrap();
}

/// "an intentional stop marks a thread whose head lost its cursor but whose binding kept it"
#[rt::test]
async fn an_intentional_stop_marks_a_thread_whose_binding_kept_the_cursor() {
    let (store, thread_id, first) = thread_with_a_cursor(Some(true)).await;
    strip_cursor_from_event_sourced_state(&store, &thread_id);
    // The runtime's fold is what `mark_threads_for_continuation` reads, so reload this thread on a fresh host rather than mutating a live one behind
    // its back.
    first.stop().await.unwrap();

    let next = host_on(&store, Some(true));
    let marked = next.orchestrator.mark_threads_for_continuation().await.unwrap();
    assert_eq!(marked, [thread_id.clone()]);
    assert_eq!(
        head_of(&store, &thread_id).continue_after_restart,
        Some(ContinueAfterRestart { turn_id: "turn-1".to_owned(), marked_at: Some(next.clock.now_iso()), ..Default::default() })
    );
    next.stop().await.unwrap();
}

/// "a thread with no cursor anywhere is not marked"
#[rt::test]
async fn a_thread_with_no_cursor_anywhere_is_not_marked() {
    let (store, thread_id, first) = thread_with_a_cursor(Some(true)).await;
    strip_cursor_from_event_sourced_state(&store, &thread_id);
    store.bindings.borrow_mut().shift_remove(&thread_id);
    first.stop().await.unwrap();

    let next = host_on(&store, Some(true));
    assert!(next.orchestrator.mark_threads_for_continuation().await.unwrap().is_empty());
    assert_eq!(head_of(&store, &thread_id).continue_after_restart, None);
    next.stop().await.unwrap();
}

/// "a create-time resume seeds the binding before any session is started"
#[rt::test]
async fn a_create_time_resume_seeds_the_binding() {
    let host = create_test_host(TestHostOptions::default());
    let thread_id = host.create_thread(TestThreadInput { resume: resume("conv-abc"), ..Default::default() }).await.unwrap();
    host.settle().await.unwrap();
    assert_eq!(cursor_of(&host.store, &thread_id), Some(json!({ "threadId": thread_id, "resume": "conv-abc" })), "the binding exists as soon as the thread does");
    host.stop().await.unwrap();
}
