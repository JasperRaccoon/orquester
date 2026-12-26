//! Port of apps/daemon/src/agent-host/orchestration/item-reads.test.ts
//!
//! Public item reads over the real store: resident streamed messages and full prompts remain readable even when the wire snapshot slims their
//! content. Retained-message reconstruction and output windows belong to the store's `tool_output` tests.
use crate::common::*;
use orq_agent_host_store_1::agent_host::store::{ThreadStoreOptions, create_thread_store};
use rt::str16;

fn said(host: &TestHost<dyn HostThreadStore>, text: &str, streaming: bool) -> DomainEvent {
    let payload = json!({ "messageId": "assistant:1", "role": "assistant", "text": text, "streaming": streaming, "turnId": null });
    domain_event(host, THREAD, "thread.message-sent", payload)
}

/// "reads the complete resident message after streamed deltas"
#[rt::test]
async fn reads_the_complete_resident_message_after_streamed_deltas() {
    let root = rt::testing::temp_dir("orq-item-reads-");
    let store = create_thread_store(ThreadStoreOptions { root_dir: root.path().to_owned(), ..Default::default() });
    let host = create_test_host_on(store.clone(), TestHostOptions::default());
    host.create_thread(TestThreadInput::default()).await.unwrap();
    // A message streamed in many deltas, then settled by a frame whose empty text keeps the body.
    let deltas: Vec<String> = (0..60).map(|i| format!("chunk {i} ✓ 😀 \"quoted\" \\ \n")).collect();
    let mut events: Vec<_> = deltas.iter().map(|text| said(&host, text, true)).collect();
    events.push(said(&host, "", false));
    host.orchestrator.ingestion_sink(THREAD, events).await.unwrap();
    host.settle().await.unwrap();

    let resident = host.orchestrator.read_item(THREAD, "assistant:1").await.unwrap().unwrap();
    assert_eq!(resident.as_message().unwrap().text, deltas.concat());
    host.stop().await.unwrap();
    store.close();
}

/// "an agent's launch prompt: the snapshot carries it slimmed and flagged, the item read serves it as stored"
#[rt::test]
async fn an_agents_launch_prompt_is_slimmed_in_the_snapshot_and_whole_in_the_item_read() {
    let root = rt::testing::temp_dir("orq-item-reads-");
    let store = create_thread_store(ThreadStoreOptions { root_dir: root.path().to_owned(), ..Default::default() });
    let host = create_test_host_on(store.clone(), TestHostOptions::default());
    host.create_thread(TestThreadInput::default()).await.unwrap();
    // Past the wire's 16 KiB cap, within the host's at-rest bound: the one range where the drill-in's "load the whole prompt" read has more.
    let prompt = format!("Audit the store.\n{}", "Context line — ✓.\n".repeat(1_100));
    let length = str16::len(&prompt);
    assert!(length > 16_384 && length <= 32_000);
    let started = runtime_event(json!({
        "eventId": "re-start", "threadId": THREAD, "createdAt": "2026-09-24T10:00:00.000Z", "type": "task.started",
        "payload": { "taskId": "agent-1", "taskType": "subagent", "description": "Audit", "prompt": prompt },
    }));
    let start = &runtime_event_to_activities(&started, RuntimeEventToActivitiesOptions::default())[0];
    sink(&host, THREAD, "thread.activity-appended", json!({ "activity": start })).await;
    host.settle().await.unwrap();

    let read = snapshot(&host, THREAD).await;
    let ThreadItem::Activity(wire) = read.items.iter().find(|item| item.id() == "re-start").unwrap() else { panic!("not an activity") };
    let slimmed = wire.payload["prompt"].as_str().unwrap();
    let mut kept = slimmed.chars();
    kept.next_back();
    assert!(prompt.starts_with(kept.as_str()), "the wire copy is the prompt's head");
    assert!(str16::len(slimmed) < length);
    assert_eq!(wire.payload["truncated"], json!(true), "the snapshot says the item read has more");

    let stored = host.orchestrator.read_item(THREAD, "re-start").await.unwrap().unwrap();
    let ThreadItem::Activity(stored) = stored else { panic!("not an activity") };
    assert_eq!(stored.payload["prompt"], json!(prompt));
    host.stop().await.unwrap();
    store.close();
}
