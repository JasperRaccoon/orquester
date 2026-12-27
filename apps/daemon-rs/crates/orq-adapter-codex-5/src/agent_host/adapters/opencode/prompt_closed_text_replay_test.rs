//! Port of apps/daemon/src/agent-host/adapters/opencode/prompt-closed-text.replay.test.ts
//!
//! Regression: a text part that a prompt closes BEFORE its closing snapshot renders once: replayed from a committed capture through the real
//! normaliser, the real ingestion and the real fold.
//!
//! With OpenRouter models OpenCode flushes a part's closing `time.end` snapshot after the tool call that follows it, so that tool's ask lands
//! first: fixture 05 records the pre-tool block's closing snapshot AFTER `question.asked`. The ask finalised the message, and the snapshot's
//! `item.completed` then appended the whole text again: the bubble read twice. Fixture 05's pre-tool block is `reasoning`; ONE field
//! (`part.type` → `"text"`) turns it into the commentary this happens to, with every frame and its order untouched.
use orq_adapter_codex_3::agent_host::adapters::opencode::protocol::as_raw_event;
use orq_adapter_codex_3::agent_host::adapters::opencode::state::{
    CreateSessionStateInput, create_session_state, make_turn_token_usage_accumulator,
};
use orq_adapter_opencode_1::agent_host::adapters::opencode::normalize::{NormalizeContext, NormalizerSignal, normalize_open_code_event};
use orq_agent_host_1::agent_host::services::IngestionDrainOptions;
use orq_agent_host_boxes_1::agent_host::adapter::Clock;
use orq_agent_host_ingestion_2::agent_host::ingestion::test_harness::{
    FakeClock, RecordingLiveness, RecordingSink, RuntimeEventOverrides, counter_id_gen, runtime_event_json,
};
use orq_agent_host_ingestion_2::agent_host::ingestion::{IngestionOptions, create_ingestion};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    DomainEvent, RuntimeMode, ThreadItem, ThreadMessageRole, apply_domain_event, create_empty_thread_state,
};
use rt::json;
use rt::testing::fixture;
use serde_json::{Value, json};
use std::cell::Cell;
use std::rc::Rc;

const FIXTURE: &str = "opencode/05-question-asked-reply-and-reject.ndjson";

/// The part a record's `message.part.updated` frame carries.
fn part_of(record: &Value) -> Option<&Value> {
    let updated = record["kind"] == "sse" && record["data"]["type"] == "message.part.updated";
    updated.then(|| &record["data"]["properties"]["part"])
}

/// fixture 05: commentary closed by the question ask folds to its text exactly once
#[rt::test]
async fn commentary_closed_by_the_ask_folds_once() {
    let mut records: Vec<Value> =
        fixture(FIXTURE).split('\n').filter(|line| !line.trim().is_empty()).map(|line| json::parse(line).unwrap()).collect();
    let is_session_create = |record: &&Value| {
        let path = record["data"]["path"].as_str().unwrap_or_default();
        record["kind"] == "http" && record["data"]["method"] == "POST" && rt::re!(r"^\/session(\?|$)").test(path)
    };
    let parent = records.iter().find(is_session_create).unwrap()["data"]["responseBody"]["id"].as_str().unwrap().to_owned();
    let pre_tool = records.iter().filter_map(part_of).find(|part| part["type"] == "reasoning").unwrap();
    let pre_tool_part_id = pre_tool["id"].as_str().unwrap().to_owned();
    let is_pre_tool = |record: &Value| part_of(record).is_some_and(|part| part["id"] == *pre_tool_part_id);

    for record in records.iter_mut().filter(|record| is_pre_tool(record)) {
        record["data"]["properties"]["part"]["type"] = json!("text");
    }
    let closes = |record: &Value| is_pre_tool(record) && record["data"]["properties"]["part"]["time"].get("end").is_some();
    let closing_index = records.iter().position(closes).unwrap();
    let ask_index = records.iter().position(|record| record["kind"] == "sse" && record["data"]["type"] == "question.asked").unwrap();
    assert!(ask_index < closing_index, "the capture's own order: the ask lands before the pre-tool part's closing snapshot");
    let closing_text = part_of(&records[closing_index]).unwrap()["text"].as_str().unwrap();

    let clock = FakeClock::new(None);
    let sink = RecordingSink::new();
    let ingestion = create_ingestion(IngestionOptions {
        clock: Some(clock.clone()),
        id_gen: Some(counter_id_gen(None)),
        ..IngestionOptions::new(sink.sink(), Rc::new(RecordingLiveness))
    });
    let mut state = create_session_state(CreateSessionStateInput {
        thread_id: "t1".to_owned(),
        open_code_session_id: parent.clone(),
        directory: "/repo".to_owned(),
        runtime_mode: RuntimeMode::ApprovalRequired,
        context_max_tokens: None,
    });
    let counter = Cell::new(0);
    let ids_clock = clock.clone();
    let ctx = NormalizeContext {
        event_id: Rc::new(move || {
            counter.set(counter.get() + 1);
            format!("evt-{}", counter.get())
        }),
        now_iso: Rc::new(move || ids_clock.now_iso()),
    };
    let on_turn = |turn_id: String| RuntimeEventOverrides { turn_id: Some(turn_id), ..Default::default() };
    let mut turn_seq = 0;

    // The runtime's half, as in `normalize.replay.test.ts`: a submitted prompt opens a turn, the first idle signal settles it.
    for record in &records {
        clock.advance(1);
        if record["kind"] == "http" {
            let path = record["data"]["path"].as_str().unwrap_or_default();
            if record["data"]["method"] == "POST" && path.contains("/prompt_async") && path.contains(&parent) {
                turn_seq += 1;
                let turn_id = format!("turn-{turn_seq}");
                state.active_turn_id = Some(turn_id.clone());
                state.prompt_generation += 1;
                state.turn_token_usage = Some(make_turn_token_usage_accumulator());
                ingestion.ingest(runtime_event_json("turn.started", json!({}), on_turn(turn_id))).await.unwrap();
            }
            continue;
        }
        let raw = if record["kind"] == "sse" { as_raw_event(&record["data"]) } else { None };
        let Some(raw) = raw else { continue };
        let result = normalize_open_code_event(&mut state, &raw, &ctx);
        for event in result.events {
            ingestion.ingest(Rc::new(event)).await.unwrap();
        }
        for signal in result.signals {
            if !matches!(signal, NormalizerSignal::StatusIdle { .. } | NormalizerSignal::SessionIdle { .. }) {
                continue;
            }
            if let Some(turn_id) = state.active_turn_id.take() {
                state.turn_token_usage = None;
                let completed = runtime_event_json("turn.completed", json!({ "state": "completed" }), on_turn(turn_id));
                ingestion.ingest(completed).await.unwrap();
            }
        }
    }
    ingestion.drain(IngestionDrainOptions::default()).await.unwrap();

    let created: DomainEvent = json::from_value(json!({
        "seq": 1, "eventId": "created", "threadId": "t1", "occurredAt": "2026-09-21T09:59:00.000Z", "commandId": null,
        "causationEventId": null, "metadata": {}, "type": "thread.created",
        "payload": {
            "projectPath": "/repo", "cwd": "/repo", "title": "New thread", "adapter": "opencode", "refId": "opencode", "accountId": "acc1",
            "home": "system", "modelSelection": { "model": "openrouter/google/gemini-3.1-flash-lite" }, "runtimeMode": "approval-required",
        },
    }))
    .unwrap();
    let mut folded = apply_domain_event(create_empty_thread_state(), &created);
    for (index, mut event) in sink.events().into_iter().enumerate() {
        event.seq = index as i64 + 2;
        folded = apply_domain_event(folded, &event);
    }
    let messages = folded.items.iter().filter_map(|item| match item {
        ThreadItem::Message(message) if message.role == ThreadMessageRole::Assistant => Some(message),
        _ => None,
    });
    let assistant: Vec<_> = messages.collect();

    assert_eq!(assistant.len(), 2, "the commentary and the answer, nothing else");
    assert_eq!(assistant[0].id, format!("assistant:{pre_tool_part_id}"));
    assert_eq!(assistant[0].text, closing_text, "the commentary holds its text exactly once, not the snapshot appended again");
    assert!(!assistant[0].streaming);
    assert_ne!(assistant[1].id, assistant[0].id, "the answer stays the turn's last message");
}
