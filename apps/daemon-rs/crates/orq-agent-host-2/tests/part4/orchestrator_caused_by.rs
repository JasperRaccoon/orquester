//! Port of apps/daemon/src/agent-host/orchestration/orchestrator.caused-by.test.ts
//!
//! The host's pass-through of `TurnCommandBody.causedBy` (unified MCP design 2026-10-15 §8.4): a new turn records it on its
//! `thread.turn-start-requested` (folded onto `Turn.causedBy`); a steer leaves the running turn's own; a user turn has none; a value that does not
//! parse is dropped.
use crate::support::*;
use orq_agent_host_boxes_1::agent_host::adapter::AgentAdapter;
use rt::Deferred;
use std::rc::Rc;

fn starts(host: &TestHost, thread_id: &str) -> Vec<Value> {
    pluck(&events(host, thread_id, "thread.turn-start-requested"), "/payload")
}

async fn turns(host: &TestHost, thread_id: &str) -> Vec<Value> {
    list(&snapshot(host, thread_id).await["turns"]).to_vec()
}

/// "a caused turn persists its exchange; a steer into it keeps that exchange"
#[rt::test]
async fn a_caused_turn_persists_its_exchange_and_a_steer_keeps_it() {
    let host = test_host();
    let thread_id = thread(&host).await;
    let caused_by = json!({ "threadId": "requester", "exchangeId": "ex-1", "hop": 2 });
    send(&host, &thread_id, "turn", json!({ "input": "from another chat", "causedBy": caused_by })).await;
    settle(&host).await;
    // The turn is still running (the scripted adapter never ends it): this is a steer.
    let other = json!({ "threadId": "other", "exchangeId": "ex-2", "hop": 5 });
    send(&host, &thread_id, "turn", json!({ "input": "steered by someone else", "causedBy": other })).await;
    settle(&host).await;
    let recorded = starts(&host, &thread_id);
    assert_eq!(recorded.len(), 1, "a steer opens no turn");
    assert_eq!(recorded[0]["causedBy"], caused_by);
    let folded = turns(&host, &thread_id).await;
    assert_eq!(folded[0]["causedBy"], caused_by, "the running turn keeps its own exchange");
    assert!(!folded.iter().any(|turn| turn["causedBy"]["exchangeId"] == "ex-2"), "the steer's exchange lands nowhere");
    stop(&host).await;
}

/// "a user turn carries none, and a malformed causedBy is dropped"
#[rt::test]
async fn a_user_turn_carries_none_and_a_malformed_one_is_dropped() {
    for body in [
        json!({ "input": "hello" }),
        json!({ "input": "hello", "causedBy": { "threadId": "", "exchangeId": "x", "hop": 1 } }),
        json!({ "input": "hello", "causedBy": "ex-1" }),
    ] {
        let host = test_host();
        let thread_id = thread(&host).await;
        send(&host, &thread_id, "turn", body.clone()).await;
        settle(&host).await;
        assert!(starts(&host, &thread_id)[0].get("causedBy").is_none(), "{body}");
        assert!(turns(&host, &thread_id).await[0].get("causedBy").is_none());
        stop(&host).await;
    }
}

/// "ifIdle: a new turn on an idle thread; with a turn active, refused (not recorded) instead of steering"
#[rt::test]
async fn if_idle_starts_on_an_idle_thread_and_is_refused_over_a_turn() {
    let host = test_host();
    let thread_id = thread(&host).await;
    send(&host, &thread_id, "turn", json!({ "input": "first", "ifIdle": true })).await;
    settle(&host).await;
    assert_eq!(starts(&host, &thread_id).len(), 1, "idle: it starts a turn");
    let id = cmd();
    let before = log(&host, &thread_id).len();
    let error = refused(
        command(&host, &thread_id, "turn", json!({ "commandId": id, "input": "would steer", "ifIdle": true })).await,
        "TURN_NOT_IDLE",
    );
    assert_eq!(error.status(), 409);
    assert_eq!(log(&host, &thread_id).len(), before, "nothing appended");
    assert!(!host.store.receipts.borrow().contains_key(&id), "not recorded: the same id may land later");
    // Without the precondition the same message steers, as before.
    send(&host, &thread_id, "turn", json!({ "commandId": id, "input": "steers" })).await;
    settle(&host).await;
    assert_eq!(starts(&host, &thread_id).len(), 1);
    stop(&host).await;
}

/// "ifIdle: a turn requested but not yet started (no settle in between) is not idle — never a steer into the user's turn"
#[rt::test]
async fn if_idle_a_turn_requested_but_not_started_is_not_idle() {
    let host = test_host();
    let thread_id = thread(&host).await;
    // The user's turn: no settle, so it may still be the pending row (send_turn not returned).
    let user = command(&host, &thread_id, "turn", json!({ "input": "the user's turn" }));
    let id = cmd();
    refused(
        command(&host, &thread_id, "turn", json!({ "commandId": id, "input": "a reply-bound message", "ifIdle": true })).await,
        "TURN_NOT_IDLE",
    );
    user.await.unwrap();
    settle(&host).await;
    let sent = events(&host, &thread_id, "thread.message-sent");
    let from_user = sent.iter().filter(|event| event["payload"]["role"] == "user").count();
    assert_eq!(from_user, 1, "the message never joined the user's turn");
    assert!(!host.store.receipts.borrow().contains_key(&id));
    stop(&host).await;
}

/// "ifIdle: a turn queued behind a compaction is not idle"
#[rt::test]
async fn if_idle_a_turn_queued_behind_a_compaction_is_not_idle() {
    let host = test_host();
    let thread_id = thread(&host).await;
    turn(&host, &thread_id, "first").await;
    end_turn(&host, &thread_id).await;
    let gate = Deferred::<()>::new();
    let (opened, original) = (gate.promise(), host.adapter.original());
    host.adapter.overrides.compact.set(Rc::new(move |id| {
        let (opened, original, id) = (opened.clone(), original.clone(), id.to_owned());
        rt::spawn(async move {
            opened.await;
            original.compact(&id).await
        })
    }));
    send(&host, &thread_id, "compact", json!({})).await;
    immediate().await;
    // No turn is active (the first settled): only the compaction in flight makes it busy.
    let thread = snapshot(&host, &thread_id).await;
    assert_eq!(thread["head"]["session"]["activeTurnId"], Value::Null, "an activeTurnId-only check would let it through");
    refused(command(&host, &thread_id, "turn", json!({ "input": "during compaction", "ifIdle": true })).await, "TURN_NOT_IDLE");
    // A user turn is queued behind it; still not idle for a reply-bound one.
    send(&host, &thread_id, "turn", json!({ "input": "queued by the user" })).await;
    refused(command(&host, &thread_id, "turn", json!({ "input": "behind the queue", "ifIdle": true })).await, "TURN_NOT_IDLE");
    gate.resolve(());
    settle(&host).await;
    stop(&host).await;
}
