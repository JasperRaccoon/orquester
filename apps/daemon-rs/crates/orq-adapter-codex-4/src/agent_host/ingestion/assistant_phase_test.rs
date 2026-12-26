//! Port of apps/daemon/src/agent-host/ingestion/assistant-phase.test.ts
//!
//! An assistant message's phase (§7.3 `messageKind`) is read from `data.phase` on every path, never guessed from `detail` (final fix wave D3).
//!
//! `detail` means two things on an `assistant_message`. Codex's LIVE normaliser mirrors the phase into it next to `data.phase`; every history
//! row, and OpenCode's live completion, carry the message TEXT in it. Reading the phase from `detail` therefore filed a resumed Codex thread's
//! commentary as its answer, and demoted, then swallowed as a marker, a reply whose whole text happened to be "commentary" or
//! "final_answer".
//!
//! A message also keeps the kind of the item that OPENED it, so an item that never completes must not lend its message to the next one (final
//! fix wave D4): Codex abandons an `agentMessage` mid-stream when the upstream stream is cut and silently re-samples, and the re-sample's text
//! used to be glued onto the abandoned commentary and filed as commentary with it.
//!
//! Everything is asserted on the REAL fold, because that is what the timeline and the MCP's `lastReply` read. Nothing here sleeps: every test
//! waits on `drain()`. It lives here, not beside ingestion, because it needs the Codex normaliser.
use crate::agent_host::adapters::codex::fold_testing::fold_codex_log;
use crate::agent_host::adapters::codex::history::project_codex_history;
use crate::agent_host::adapters::codex::normalise::RuntimeEventDraft;
use crate::agent_host::adapters::codex::test_support::{fixture_names, normaliser, notifications, notify};
use indexmap::IndexMap;
use orq_agent_host_1::agent_host::services::{AppendableDomainEvent, IngestionDrainOptions};
use orq_agent_host_ingestion_2::agent_host::ingestion::test_harness::{FakeClock, RecordingLiveness, RecordingSink, counter_id_gen};
use orq_agent_host_ingestion_2::agent_host::ingestion::{IngestionOptions, create_ingestion};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    DomainEvent, HISTORICAL_RAW_SOURCE, ProviderThreadTurnSnapshot, RuntimeEvent, ThreadItem, ThreadMessageItem, ThreadMessageRole, ThreadSnapshot,
};
use serde_json::{Value, json};
use std::rc::Rc;

const THREAD_ID: &str = "t1";
const CREATED_AT: &str = "2026-09-21T10:00:00.000Z";

/// One event as a live adapter delivers it: `at` is its envelope's own fields. Its id is given by [`ingest_all`].
fn live(r#type: &str, payload: Value, at: &Value) -> RuntimeEvent {
    let mut event = json!({ "eventId": "", "threadId": THREAD_ID, "createdAt": CREATED_AT, "type": r#type, "payload": payload });
    for (key, value) in at.as_object().into_iter().flatten() {
        event[key.as_str()] = value.clone();
    }
    serde_json::from_value(event).unwrap_or_else(|error| panic!("{type}: {error}"))
}

/// The same, tagged the way every `projectHistory` tags a replayed row.
fn historical(r#type: &str, payload: Value, at: &Value) -> RuntimeEvent {
    let mut at = at.clone();
    at["raw"] = json!({ "source": HISTORICAL_RAW_SOURCE, "payload": null });
    live(r#type, payload, &at)
}

/// Stamp an adapter draft into a runtime event, as the session does.
fn stamped(draft: RuntimeEventDraft) -> RuntimeEvent {
    draft.stamp(String::new(), THREAD_ID.to_owned(), CREATED_AT.to_owned())
}

async fn ingest_all(events: Vec<RuntimeEvent>) -> Vec<AppendableDomainEvent> {
    let sink = RecordingSink::new();
    let ingestion = create_ingestion(IngestionOptions {
        clock: Some(FakeClock::new(None)),
        id_gen: Some(counter_id_gen(None)),
        ..IngestionOptions::new(sink.sink(), Rc::new(RecordingLiveness))
    });
    for (index, mut event) in events.into_iter().enumerate() {
        event.event_id = format!("pe{}", index + 1);
        ingestion.ingest(Rc::new(event)).await.expect("ingest");
    }
    ingestion.drain(IngestionDrainOptions::default()).await.expect("drain");
    sink.events()
}

/// Stamp sequences the way the store does and fold. `thread.created` is the host's, not ingestion's, so it is prepended here.
fn fold_messages(events: &[AppendableDomainEvent]) -> IndexMap<String, Rc<ThreadMessageItem>> {
    let created: DomainEvent = serde_json::from_value(json!({
        "seq": 1, "eventId": "created", "threadId": THREAD_ID, "occurredAt": "2026-09-21T09:59:00.000Z", "commandId": null,
        "causationEventId": null, "metadata": {}, "type": "thread.created",
        "payload": {
            "projectPath": "/w/p", "cwd": "/w/p", "title": "New thread", "adapter": "codex", "refId": "codex", "accountId": "acc1",
            "home": "system", "modelSelection": { "model": "gpt-5.5" }, "runtimeMode": "approval-required",
        },
    }))
    .expect("thread.created");
    let mut log = vec![created];
    for event in events {
        let mut event = event.clone();
        event.seq = log.len() as i64 + 1;
        log.push(event);
    }
    let state = fold_codex_log(&log);
    let messages = state.items.iter().filter_map(|item| match item {
        ThreadItem::Message(message) => Some((message.id.clone(), message.clone())),
        ThreadItem::Activity(_) => None,
    });
    messages.collect()
}

/// What the user sees of one message: its text and which kind of bubble.
fn seen(messages: &IndexMap<String, Rc<ThreadMessageItem>>, id: &str) -> Value {
    messages.get(id).map_or(Value::Null, |message| json!([message.text, message.message_kind]))
}

/// A Codex `agentMessage`: complete, as `thread/turns/list` returns it, or as the live `item/*` notifications carry it (`text` empty on
/// `item/started`).
fn agent_message(id: &str, text: &str, phase: &str) -> Value {
    json!({ "type": "agentMessage", "id": id, "text": text, "phase": phase, "memoryCitation": null, "delivery": null, "questions": null })
}

/// Server notifications through a fresh, REAL Codex normaliser, stamped as the session stamps them.
fn through_codex_normaliser(notifications: &[(String, Value)]) -> Vec<RuntimeEvent> {
    let normaliser = normaliser();
    notifications.iter().flat_map(|(method, params)| notify(&normaliser, method, params)).map(stamped).collect()
}

/// A `turn/started` / `turn/completed` turn object, shaped as fixture 05 records it.
fn codex_turn(id: &str, status: &str) -> Value {
    let settled = status == "completed";
    json!({
        "id": id, "items": [], "itemsView": "notLoaded", "status": status, "error": null, "startedAt": 1_789_961_264,
        "completedAt": settled.then_some(1_789_961_294), "durationMs": settled.then_some(29_575),
    })
}

// (a) Codex history: the phase comes from `data.phase`, `detail` is the text

/// "never drops a replayed message whose whole text is its own phase word"
#[rt::test(paused)]
async fn a_replayed_phase_word_is_kept() {
    // On a replayed row `detail` IS the text, even when it spells the phase. The live stream keeps the same message (its text arrives as
    // deltas), so treating it as a marker here would lose it from the resumed thread only.
    let items = vec![agent_message("a1", "commentary", "commentary"), agent_message("a2", "final_answer", "final_answer")];
    let turn = ProviderThreadTurnSnapshot { id: "turn-1".to_owned(), items };
    let drafts = project_codex_history(&ThreadSnapshot { thread_id: THREAD_ID.to_owned(), turns: vec![turn] });
    let messages = fold_messages(&ingest_all(drafts.into_iter().map(stamped).collect()).await);
    assert_eq!(seen(&messages, "assistant:a1"), json!(["commentary", "commentary"]));
    assert_eq!(seen(&messages, "assistant:a2"), json!(["final_answer", "answer"]));
}

// (b) No `data.phase`: `detail` is text, whatever it says

const PHASE_WORDS: [&str; 2] = ["commentary", "Final_Answer"];

/// `adapters/opencode/normalize.ts`: the completion repeats the text.
fn opencode_completion(text: &str) -> Value {
    json!({ "itemType": "assistant_message", "status": "completed", "title": "Assistant message", "detail": text })
}

/// "live, streamed then completed (OpenCode's shape): ${text}"
#[rt::test(paused)]
async fn a_streamed_phase_word_is_an_answer() {
    for text in PHASE_WORDS {
        let turn = json!({ "turnId": "turn-1", "itemId": "part-1" });
        let events = vec![
            live("content.delta", json!({ "streamKind": "assistant_text", "delta": text }), &turn),
            live("item.completed", opencode_completion(text), &turn),
        ];
        assert_eq!(seen(&fold_messages(&ingest_all(events).await), "assistant:part-1"), json!([text, "answer"]));
    }
}

/// "live, a completion standing in for deltas that never came: ${text}"
#[rt::test(paused)]
async fn a_completed_phase_word_is_an_answer() {
    for text in PHASE_WORDS {
        let events = vec![live("item.completed", opencode_completion(text), &json!({ "turnId": "turn-1", "itemId": "part-1" }))];
        assert_eq!(seen(&fold_messages(&ingest_all(events).await), "assistant:part-1"), json!([text, "answer"]));
    }
}

/// "history (Grok's and OpenCode's shape): ${text}"
#[rt::test(paused)]
async fn a_historical_phase_word_is_an_answer() {
    for text in PHASE_WORDS {
        let turn = json!({ "turnId": "turn-1" });
        let completion = json!({ "itemType": "assistant_message", "status": "completed", "detail": text });
        let events = vec![
            historical("turn.started", json!({}), &turn),
            historical("item.completed", completion, &json!({ "turnId": "turn-1", "itemId": "a1" })),
            historical("turn.completed", json!({ "state": "completed" }), &turn),
        ];
        assert_eq!(seen(&fold_messages(&ingest_all(events).await), "assistant:a1"), json!([text, "answer"]));
    }
}

// (c) Codex live, the phase in BOTH fields: unchanged, on the real captures

/// What a capture itself says about each `agentMessage`, by item id: its phase, the whole text its `item/completed` carries, and the deltas it
/// streamed.
#[derive(Default)]
struct Recorded {
    phases: IndexMap<String, Option<String>>,
    completed_texts: IndexMap<String, String>,
    streamed_texts: IndexMap<String, String>,
}

fn recorded(notifications: &[(String, Value)]) -> Recorded {
    let text = |value: &Value| value.as_str().unwrap_or_default().to_owned();
    let mut recorded = Recorded::default();
    for (method, params) in notifications {
        let item = &params["item"];
        match method.as_str() {
            "item/started" | "item/completed" if item["type"] == "agentMessage" => {
                recorded.phases.insert(text(&item["id"]), item["phase"].as_str().map(str::to_owned));
                if method == "item/completed" {
                    recorded.completed_texts.insert(text(&item["id"]), text(&item["text"]));
                }
            }
            "item/agentMessage/delta" => {
                recorded.streamed_texts.entry(text(&params["itemId"])).or_default().push_str(&text(&params["delta"]));
            }
            _ => {}
        }
    }
    recorded
}

/// "every capture: each assistant bubble is ONE recorded agentMessage, of its phase, with its own text"
#[rt::test(paused)]
async fn every_capture_bubble_is_one_message() {
    for name in fixture_names() {
        let notifications = notifications(&name);
        let Recorded { phases, completed_texts, streamed_texts } = recorded(&notifications);
        let bubbles = fold_messages(&ingest_all(through_codex_normaliser(&notifications)).await);
        for bubble in bubbles.values().filter(|bubble| bubble.role == ThreadMessageRole::Assistant) {
            let item_id = bubble.id.strip_prefix("assistant:").unwrap_or(&bubble.id);
            // A phase marker never becomes a bubble of its own.
            let phase = phases.get(item_id).unwrap_or_else(|| panic!("{name}: {} is not a recorded agentMessage", bubble.id));
            let expected = if phase.as_deref() == Some("commentary") { "commentary" } else { "answer" };
            assert_eq!(json!(bubble.message_kind), expected, "{name} {}", bubble.id);
            // …and never becomes its text, nor does another item's (D4). A completed item reads exactly what its `item/completed` recorded;
            // the one item the corpus abandons (05) reads exactly the deltas it streamed before its re-sample opened a bubble of its own.
            let text = completed_texts.get(item_id).or_else(|| streamed_texts.get(item_id));
            assert_eq!(Some(&bubble.text), text, "{name} {}", bubble.id);
        }
        // Every agentMessage that said anything has a bubble: none of them vanished into another's.
        for (item_id, text) in streamed_texts.iter().chain(&completed_texts) {
            if !text.trim().is_empty() {
                assert!(bubbles.contains_key(&format!("assistant:{item_id}")), "{name}: {item_id} has no bubble");
            }
        }
    }
}

// (D4) An abandoned assistant message is closed before the next one starts

/// An `item.*` payload of an `agentMessage` whose phase is as Codex's live normaliser reports it: in `detail` AND in `data.phase`.
fn codex_live(phase: &str) -> Value {
    json!({ "itemType": "assistant_message", "detail": phase, "data": { "phase": phase, "delivery": null, "questions": null } })
}

fn delta(text: &str) -> Value {
    json!({ "streamKind": "assistant_text", "delta": text })
}

/// Every `thread.message-sent` of one message, in log order: `(index, streaming)` of its deltas and its close.
fn message_rows(events: &[AppendableDomainEvent], message_id: &str) -> Vec<(usize, bool)> {
    let sent = events.iter().enumerate().filter_map(|(index, event)| event.as_message_sent().map(|sent| (index, sent)));
    sent.filter(|(_, sent)| sent.payload.message_id == message_id).map(|(index, sent)| (index, sent.payload.streaming)).collect()
}

/// The indexes of a message's closes.
fn closes(rows: &[(usize, bool)]) -> Vec<usize> {
    rows.iter().filter(|(_, streaming)| !streaming).map(|(index, _)| *index).collect()
}

/// The message is closed once, by its last row.
fn assert_closed_once(events: &[AppendableDomainEvent], message_id: &str) {
    let rows = message_rows(events, message_id);
    let last = rows.last().expect("the message has rows").0;
    assert_eq!(closes(&rows), [last], "{message_id} is closed once, by its own completion");
}

/// "(a) abandoned commentary, then the final answer: two messages, and lastReply reads the answer alone"
#[rt::test(paused)]
async fn an_abandoned_commentary_and_its_answer_are_two() {
    let fragment = "I'll keep the plan self-contained and mark the one repo-derived";
    let answer = "LICENSE is MIT, held by the project authors.";
    let item_frame = |method: &str, stamp: &str, at: i64, item: Value| {
        (method.to_owned(), json!({ "threadId": "codex-thread", "turnId": "turn-1", stamp: at, "item": item }))
    };
    let delta_frame = |item_id: &str, delta: &str| {
        let params = json!({ "threadId": "codex-thread", "turnId": "turn-1", "itemId": item_id, "delta": delta });
        ("item/agentMessage/delta".to_owned(), params)
    };
    let turn_frame = |method: &str, status: &str| {
        (method.to_owned(), json!({ "threadId": "codex-thread", "turn": codex_turn("turn-1", status) }))
    };
    let events = through_codex_normaliser(&[
        turn_frame("turn/started", "inProgress"),
        item_frame("item/started", "startedAtMs", 1, agent_message("msg-a", "", "commentary")),
        delta_frame("msg-a", "I'll keep the plan self-contained "),
        delta_frame("msg-a", "and mark the one repo-derived"),
        // The upstream stream is cut here: `msg-a` never completes, and Codex silently re-samples (fixture 05's own shape, t 17754–21063), with
        // the re-sample being the final answer, the case that lost the answer.
        item_frame("item/started", "startedAtMs", 2, agent_message("msg-b", "", "final_answer")),
        delta_frame("msg-b", "LICENSE is MIT, "),
        delta_frame("msg-b", "held by the project authors."),
        item_frame("item/completed", "completedAtMs", 3, agent_message("msg-b", answer, "final_answer")),
        turn_frame("turn/completed", "completed"),
    ]);
    // The adapter really abandons `msg-a`: its only completion is the empty one the normaliser synthesises.
    let completions: Value = events
        .iter()
        .filter(|event| event.item_id.as_deref() == Some("msg-a"))
        .filter_map(|event| event.as_item_completed().map(|completed| json!(completed.payload)))
        .collect();
    assert_eq!(completions, json!([{ "itemType": "assistant_message", "status": "completed" }]));

    let domain = ingest_all(events).await;
    let messages = fold_messages(&domain);
    let assistant = messages.values().filter(|message| message.role == ThreadMessageRole::Assistant).map(|message| message.id.as_str());
    assert_eq!(assistant.collect::<Vec<_>>(), ["assistant:msg-a", "assistant:msg-b"]);
    assert_eq!(seen(&messages, "assistant:msg-a"), json!([fragment, "commentary"]));
    assert_eq!(seen(&messages, "assistant:msg-b"), json!([answer, "answer"]));
    // The abandoned message is closed BEFORE the answer's first row: it ends with the text it had, exactly as its own completion would have
    // ended it.
    let close_a = closes(&message_rows(&domain, "assistant:msg-a"));
    assert_eq!(close_a.len(), 1);
    assert!(close_a[0] < message_rows(&domain, "assistant:msg-b")[0].0);
}

/// "(c) a restarted SAME item keeps its one message"
#[rt::test(paused)]
async fn a_restarted_item_keeps_its_message() {
    let item = json!({ "turnId": "turn-1", "itemId": "msg-a" });
    let domain = ingest_all(vec![
        live("item.started", codex_live("commentary"), &item),
        live("content.delta", delta("Hello, "), &item),
        // The same item announced again (the same base key), so nothing was abandoned.
        live("item.started", codex_live("commentary"), &item),
        live("content.delta", delta("world."), &item),
        live("item.completed", codex_live("commentary"), &item),
        live("turn.completed", json!({ "state": "completed" }), &json!({ "turnId": "turn-1" })),
    ])
    .await;
    let messages = fold_messages(&domain);
    assert_eq!(messages.keys().collect::<Vec<_>>(), ["assistant:msg-a"]);
    assert_eq!(seen(&messages, "assistant:msg-a"), json!(["Hello, world.", "commentary"]));
    // Closed once, by its own completion, never by its own restart.
    assert_closed_once(&domain, "assistant:msg-a");
}

/// "(c) an item.started that names no item proves no abandonment"
#[rt::test(paused)]
async fn a_nameless_start_closes_nothing() {
    let item = json!({ "turnId": "turn-1", "itemId": "msg-a" });
    let status = |status: &str| json!({ "itemType": "assistant_message", "status": status });
    let domain = ingest_all(vec![
        live("content.delta", delta("Hello, "), &item),
        // No item id: nothing says this is another item, so nothing is closed.
        live("item.started", status("inProgress"), &json!({ "turnId": "turn-1" })),
        live("content.delta", delta("world."), &item),
        live("item.completed", status("completed"), &item),
    ])
    .await;
    assert_eq!(seen(&fold_messages(&domain), "assistant:msg-a"), json!(["Hello, world.", "answer"]));
    assert_closed_once(&domain, "assistant:msg-a");
}

/// An `assistant_message` payload, the agent's when it names one.
fn assistant(status: &str, agent_id: Option<&str>) -> Value {
    let mut payload = json!({ "itemType": "assistant_message", "status": status });
    if let Some(agent_id) = agent_id {
        payload["agentId"] = json!(agent_id);
    }
    payload
}

/// "(c) a subagent's assistant item leaves the parent's open message alone"
#[rt::test(paused)]
async fn a_subagents_item_leaves_the_parents_message() {
    let parent = json!({ "turnId": "turn-1", "itemId": "msg-p" });
    let agent = json!({ "turnId": "turn-1", "itemId": "msg-s", "agentId": "task-1" });
    let domain = ingest_all(vec![
        live("item.started", assistant("inProgress", None), &parent),
        live("content.delta", delta("Parent, "), &parent),
        // A subagent narrates inside the parent's turn: Claude's nested block, every event stamped with the agent.
        live("item.started", assistant("inProgress", Some("task-1")), &agent),
        live("content.delta", delta("Agent says"), &agent),
        live("item.completed", assistant("completed", Some("task-1")), &agent),
        live("content.delta", delta("continued."), &parent),
        live("item.completed", assistant("completed", None), &parent),
        live("turn.completed", json!({ "state": "completed" }), &json!({ "turnId": "turn-1" })),
    ])
    .await;
    let messages = fold_messages(&domain);
    assert_eq!(seen(&messages, "assistant:msg-p"), json!(["Parent, continued.", "answer"]));
    let agents = messages.get("assistant:agent:task-1:msg-s").expect("the agent's message");
    assert_eq!(agents.text, "Agent says");
    assert_eq!(agents.agent_id.as_deref(), Some("task-1"));
    assert_closed_once(&domain, "assistant:msg-p");
}

/// "(c) …and a parent's new item leaves a subagent's open message alone"
#[rt::test(paused)]
async fn a_parents_item_leaves_a_subagents_message() {
    let agent = json!({ "turnId": "turn-1", "itemId": "msg-s", "agentId": "task-1" });
    let parent = json!({ "turnId": "turn-1", "itemId": "msg-p" });
    let domain = ingest_all(vec![
        live("item.started", assistant("inProgress", Some("task-1")), &agent),
        live("content.delta", delta("Agent "), &agent),
        live("item.started", assistant("inProgress", None), &parent),
        live("content.delta", delta("Parent."), &parent),
        live("content.delta", delta("continues."), &agent),
        live("item.completed", assistant("completed", Some("task-1")), &agent),
        live("turn.completed", json!({ "state": "completed" }), &json!({ "turnId": "turn-1" })),
    ])
    .await;
    let messages = fold_messages(&domain);
    let text = |id: &str| messages.get(id).map(|message| message.text.as_str());
    assert_eq!(text("assistant:agent:task-1:msg-s"), Some("Agent continues."));
    assert_eq!(text("assistant:msg-p"), Some("Parent."));
    assert_closed_once(&domain, "assistant:agent:task-1:msg-s");
}

// (D4) The completion drops a phase-marker `detail`, never `data.text`

/// A completion whose `data.text` rides beside the phase marker.
fn completion_with_text() -> Value {
    let data = json!({ "phase": "commentary", "text": "I'll read the config first.", "delivery": null, "questions": null });
    json!({ "itemType": "assistant_message", "detail": "commentary", "data": data })
}

/// "data.text stands in for deltas that never arrived, even beside a marker detail"
#[rt::test(paused)]
async fn data_text_stands_in_for_missing_deltas() {
    // Codex does not forward `item.text` today; the day it does, it rides `data.text` next to the marker, and the marker must not take it
    // along.
    let events = vec![live("item.completed", completion_with_text(), &json!({ "turnId": "turn-1", "itemId": "a1" }))];
    let messages = fold_messages(&ingest_all(events).await);
    assert_eq!(seen(&messages, "assistant:a1"), json!(["I'll read the config first.", "commentary"]));
}

/// "…and never prints a streamed message twice"
#[rt::test(paused)]
async fn data_text_is_never_printed_twice() {
    let item = json!({ "turnId": "turn-1", "itemId": "a1" });
    let events = vec![
        live("item.started", codex_live("commentary"), &item),
        live("content.delta", delta("I'll read the config first."), &item),
        live("item.completed", completion_with_text(), &item),
    ];
    let messages = fold_messages(&ingest_all(events).await);
    assert_eq!(seen(&messages, "assistant:a1"), json!(["I'll read the config first.", "commentary"]));
}
