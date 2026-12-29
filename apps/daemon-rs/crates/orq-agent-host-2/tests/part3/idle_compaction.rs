//! Port of apps/daemon/src/agent-host/orchestration/idle-compaction.test.ts
use crate::common::*;

const EXPIRES_AT: &str = "2026-10-22T13:00:00.000Z";

/// One completed turn whose last request wrote a 1h cache over 250k tokens of context. Answers its id.
async fn idle_thread(host: &TestHost) -> String {
    host.create_thread(TestThreadInput::default()).await.unwrap();
    say(host, THREAD, "build it").await;
    let turn = host.adapter.turn_ids.borrow().last().cloned();
    let usage = activity_row(
        host,
        json!({
            "id": "usage-1", "activityKind": "context-window.updated", "summary": "Context window updated", "turnId": turn,
            "payload": { "usedTokens": 250_000, "maxTokens": 1_000_000, "promptCacheTtlMs": 3_600_000, "promptCacheExpiresAt": EXPIRES_AT },
        }),
    );
    let events = vec![
        domain_event(host, THREAD, "thread.activity-appended", json!({ "activity": usage })),
        domain_event(host, THREAD, "thread.session-set", json!({ "session": { "status": "ready", "activeTurnId": null } })),
    ];
    host.orchestrator.ingestion_sink(THREAD, events).await.unwrap();
    host.settle().await.unwrap();
    summary(host, THREAD)["latestTurn"]["turnId"].as_str().expect("the turn settled with the provider's id").to_owned()
}
fn compact_calls(host: &TestHost) -> usize {
    calls_of(&host.adapter, ScriptedCallKind::Compact).len()
}
/// `summary.idleCompaction`; an absent one is not `null`.
fn candidate(host: &TestHost) -> Value {
    summary(host, THREAD).get("idleCompaction").expect("the host reports it").clone()
}
async fn compact(host: &TestHost, turn_id: &str) -> Result<CommandReceiptResponse> {
    command(host, THREAD, "compact", json!({ "idle": { "turnId": turn_id } })).await
}

/// "the summary reports the cache the latest completed turn left, and nothing once it was compacted"
#[rt::test]
async fn the_summary_reports_the_cache_the_latest_completed_turn_left() {
    let host = create_test_host(TestHostOptions::default());
    let turn_id = idle_thread(&host).await;
    let expected = json!({ "turnId": turn_id, "usedTokens": 250_000, "promptCacheExpiresAt": EXPIRES_AT, "promptCacheTtlMs": 3_600_000 });
    assert_eq!(candidate(&host), expected);

    run(&host, THREAD, "compact", json!({ "commandId": format!("idle-compact:{THREAD}:{turn_id}"), "idle": { "turnId": turn_id } })).await;
    assert_eq!(compact_calls(&host), 1);
    let sent = messages(&host, THREAD).pop().unwrap();
    assert_eq!((sent.text.as_str(), sent.sent_by), ("/compact", Some(ThreadMessageSentBy::IdleCompaction)));
    // Never a compaction of a compaction.
    assert_eq!(candidate(&host), Value::Null);
    host.stop().await.unwrap();
}

/// "the same command id again is answered from its receipt: one compaction"
#[rt::test]
async fn the_same_command_id_again_is_answered_from_its_receipt() {
    let host = create_test_host(TestHostOptions::default());
    let turn_id = idle_thread(&host).await;
    let body = json!({ "commandId": format!("idle-compact:{THREAD}:{turn_id}"), "idle": { "turnId": turn_id } });
    let first = command(&host, THREAD, "compact", body.clone()).await.unwrap();
    host.settle().await.unwrap();
    let again = command(&host, THREAD, "compact", body).await.unwrap();
    host.settle().await.unwrap();
    assert_eq!(to_value(&again), to_value(&first));
    assert_eq!(compact_calls(&host), 1);
    host.stop().await.unwrap();
}

/// "refuses without a receipt when the chat moved on or is not idle; the same id compacts once it is idle"
#[rt::test]
async fn refuses_without_a_receipt_and_the_same_id_compacts_once_idle() {
    let host = create_test_host(TestHostOptions::default());
    let turn_id = idle_thread(&host).await;
    let before = host.store.log(THREAD).len();
    assert_eq!(refused(compact(&host, "older-turn").await), "TURN_NOT_IDLE");
    assert_eq!(refused(compact(&host, "").await), "INVALID_COMMAND");

    open_approval(&host, "r1", THREAD).await;
    host.settle().await.unwrap();
    let with_approval = host.store.log(THREAD).len();
    assert_eq!(with_approval, before + 1);
    let body = json!({ "commandId": cmd(), "idle": { "turnId": turn_id } });
    assert_eq!(refused(command(&host, THREAD, "compact", body.clone()).await), "TURN_NOT_IDLE");
    assert_eq!(host.store.log(THREAD).len(), with_approval, "nothing was recorded");
    assert_eq!(compact_calls(&host), 0);

    // The approval is answered: the SAME id, retried inside the window, compacts: no receipt replays the refusal.
    let resolved = json!({
        "id": "approval-resolved:r1", "tone": "approval", "activityKind": "approval.resolved", "summary": "Approval resolved",
        "payload": { "requestId": "r1", "decision": "accept" },
    });
    push_activity(&host, THREAD, resolved).await;
    host.settle().await.unwrap();
    run(&host, THREAD, "compact", body).await;
    assert_eq!(compact_calls(&host), 1);
    host.stop().await.unwrap();
}

/// "a new turn replaces the candidate; a plain compaction is not labelled"
#[rt::test]
async fn a_new_turn_replaces_the_candidate_and_a_plain_compaction_is_not_labelled() {
    let host = create_test_host(TestHostOptions::default());
    let turn_id = idle_thread(&host).await;
    say(&host, THREAD, "one more thing").await;
    assert_eq!(candidate(&host), Value::Null, "a running turn is not idle");
    assert_eq!(refused(compact(&host, &turn_id).await), "TURN_NOT_IDLE");
    host.stop().await.unwrap();

    let plain = create_test_host(TestHostOptions::default());
    idle_thread(&plain).await;
    run(&plain, THREAD, "compact", json!({})).await;
    assert_eq!(messages(&plain, THREAD).last().unwrap().sent_by, None);
    plain.stop().await.unwrap();
}

/// "a host restarted on the same log reports the same candidate"
#[rt::test]
async fn a_host_restarted_on_the_same_log_reports_the_same_candidate() {
    let host = create_test_host(TestHostOptions::default());
    let turn_id = idle_thread(&host).await;
    let before = candidate(&host);
    host.orchestrator.stop().await.unwrap();
    let next = create_test_host(TestHostOptions { store: Some(host.store.clone()), ..Default::default() });
    snapshot(&next, THREAD).await;
    assert_eq!(candidate(&next), before);
    assert_eq!(candidate(&next)["turnId"], json!(turn_id));
    next.stop().await.unwrap();
}
