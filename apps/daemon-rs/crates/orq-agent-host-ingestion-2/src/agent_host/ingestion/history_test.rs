//! Port of apps/daemon/src/agent-host/ingestion/history.test.ts
//!
//! Historical runtime events rebuild the timeline without changing live work.
use super::test_harness::{FakeClock, RecordingSink, RuntimeEventOverrides, counter_id_gen, runtime_event_json};
use super::*;
use orq_agent_host_orchestration_2::agent_host::orchestration::liveness::create_liveness_registry;
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    HISTORICAL_RAW_SOURCE, RuntimeEventRaw, RuntimeEventRawSource, ThreadFoldState, ThreadItem, ThreadMessageItem, TurnTokenUsageStatus,
    apply_domain_event, create_empty_thread_state,
};

const THREAD_ID: &str = "t1";

struct Replay {
    sink: Rc<RecordingSink>,
    liveness: Rc<dyn LivenessRegistry>,
    checkpoint_calls: Rc<RefCell<Vec<String>>>,
}

async fn replay(events: &[Rc<RuntimeEvent>]) -> Replay {
    let sink = RecordingSink::new();
    let liveness = create_liveness_registry(Default::default());
    let checkpoint_calls: Rc<RefCell<Vec<String>>> = Rc::default();
    let calls = checkpoint_calls.clone();
    let ingestion = create_ingestion(IngestionOptions {
        clock: Some(FakeClock::new(None)),
        id_gen: Some(counter_id_gen(None)),
        placeholder_checkpoint: Some(Rc::new(move |input| {
            calls.borrow_mut().push(input.turn_id);
            Ok(Some(PlaceholderCheckpoint { turn_count: 1 }))
        })),
        ..IngestionOptions::new(sink.sink(), liveness.clone())
    });
    for event in events {
        ingestion.ingest(event.clone()).await.unwrap();
    }
    ingestion.drain(IngestionDrainOptions::default()).await.unwrap();
    Replay { sink, liveness, checkpoint_calls }
}

fn fold(events: &[AppendableDomainEvent]) -> ThreadFoldState {
    let created: DomainEvent = serde_json::from_value(json!({
        "seq": 1, "eventId": "created", "threadId": THREAD_ID, "occurredAt": "2026-09-21T09:00:00.000Z", "commandId": null,
        "causationEventId": null, "metadata": {}, "type": "thread.created",
        "payload": {
            "projectPath": "/w/p", "cwd": "/w/p", "title": "New thread", "adapter": "claude", "refId": "claude", "accountId": "acc1",
            "home": "system", "modelSelection": { "model": "sonnet" }, "runtimeMode": "approval-required"
        }
    }))
    .unwrap();
    let mut state = apply_domain_event(create_empty_thread_state(), &created);
    for (event, seq) in events.iter().zip(2..) {
        let mut event = event.clone();
        event.seq = seq;
        state = apply_domain_event(state, &event);
    }
    state
}

fn messages(events: &[AppendableDomainEvent]) -> Vec<Rc<ThreadMessageItem>> {
    let items = fold(events).items;
    items.iter().filter_map(|item| if let ThreadItem::Message(message) = item { Some(message.clone()) } else { None }).collect()
}

fn role_text(events: &[AppendableDomainEvent]) -> Vec<String> {
    messages(events).iter().map(|message| format!("{}:{}", message.role, message.text)).collect()
}

// The invariants a replayed row owes, whatever produced it

thread_local!(static HISTORICAL_COUNTER: Cell<i64> = const { Cell::new(0) });

/// One replayed event, of `turn-1` unless `turn_id` is `None`.
fn historical(r#type: &str, payload: Value, turn_id: Option<&str>, item_id: Option<&str>) -> Rc<RuntimeEvent> {
    HISTORICAL_COUNTER.set(HISTORICAL_COUNTER.get() + 1);
    let raw = RuntimeEventRaw { source: RuntimeEventRawSource::from(HISTORICAL_RAW_SOURCE), method: None, message_type: None, payload: Value::Null };
    let overrides = RuntimeEventOverrides {
        event_id: Some(format!("he{}", HISTORICAL_COUNTER.get())),
        turn_id: turn_id.map(str::to_owned),
        item_id: item_id.map(str::to_owned),
        raw: Some(raw),
        ..Default::default()
    };
    runtime_event_json(r#type, payload, overrides)
}

fn turn_event(r#type: &str, payload: Value) -> Rc<RuntimeEvent> {
    historical(r#type, payload, Some("turn-1"), None)
}

/// A completed item of `turn-1`.
fn item(item_type: &str, detail: &str, item_id: &str) -> Rc<RuntimeEvent> {
    historical("item.completed", json!({ "itemType": item_type, "status": "completed", "detail": detail }), Some("turn-1"), Some(item_id))
}

// E6: a replayed row never looks live

/// "a historical turn settles WITHOUT touching session status"
#[rt::test]
async fn a_historical_turn_settles_without_touching_session_status() {
    let Replay { sink, .. } = replay(&[
        turn_event("turn.started", json!({})),
        item("user_message", "do it", "u1"),
        item("assistant_message", "done", "a1"),
        turn_event(
            "turn.completed",
            json!({ "state": "completed", "tokenUsage": { "usageScope": "main_agent", "usageStatus": "unavailable", "hasSubagents": false } }),
        ),
    ])
    .await;

    assert_eq!(sink.of_type(DomainEvent::as_session_set).len(), 0, "history must not move the live session");
    let state = fold(&sink.events());
    assert_eq!(state.head.as_ref().map(|head| head.session.status), Some(ThreadSessionStatus::Idle));
    let turn = state.turns.iter().find(|turn| turn.turn_id.as_deref() == Some("turn-1")).expect("the replayed turn produced no row");
    assert_eq!(turn.state, TurnState::Completed);
    assert_eq!(turn.token_usage.as_ref().map(|usage| usage.usage_status), Some(TurnTokenUsageStatus::Unavailable));
    assert_eq!(turn.completed_at.as_deref(), Some("2026-09-21T10:00:00.000Z"));
    assert_eq!(turn.assistant_message_id.as_deref(), Some("assistant:a1"));
}

/// "a half-replayed transcript leaves NO running turn"
#[rt::test]
async fn a_half_replayed_transcript_leaves_no_running_turn() {
    let Replay { sink, .. } = replay(&[turn_event("turn.started", json!({}))]).await;
    assert_eq!(fold(&sink.events()).turns.len(), 0);
}

/// "an interrupted historical turn replays as interrupted, not completed"
#[rt::test]
async fn an_interrupted_historical_turn_replays_as_interrupted() {
    let Replay { sink, .. } =
        replay(&[turn_event("turn.started", json!({})), turn_event("turn.completed", json!({ "state": "interrupted" }))]).await;
    assert_eq!(fold(&sink.events()).turns.first().map(|turn| turn.state), Some(TurnState::Interrupted));
}

/// "history feeds neither liveness nor the checkpoint service"
#[rt::test]
async fn history_feeds_neither_liveness_nor_the_checkpoint_service() {
    let Replay { sink, liveness, checkpoint_calls } = replay(&[
        turn_event("turn.started", json!({})),
        turn_event("task.started", json!({ "taskId": "task-1", "taskType": "subagent" })),
        turn_event("turn.diff.updated", json!({ "unifiedDiff": "d" })),
        turn_event("turn.completed", json!({ "state": "completed" })),
    ])
    .await;
    assert_eq!(liveness.live_agent_count(THREAD_ID), 0, "a replayed task is not live work");
    assert_eq!(*checkpoint_calls.borrow(), Vec::<String>::new(), "history never invokes checkpoint creation");
    assert_eq!(sink.of_type(DomainEvent::as_turn_diff_completed).len(), 0);
}

/// "a replayed provider name never retitles the thread"
#[rt::test]
async fn a_replayed_provider_name_never_retitles_the_thread() {
    let Replay { sink, .. } = replay(&[historical("thread.metadata.updated", json!({ "name": "An old name" }), None, None)]).await;
    assert_eq!(sink.of_type(DomainEvent::as_meta_updated).len(), 0);
}

/// "replayed messages are complete, never streaming"
#[rt::test]
async fn replayed_messages_are_complete_never_streaming() {
    let Replay { sink, .. } = replay(&[item("user_message", "hi", "u1"), item("reasoning", "thinking", "r1")]).await;
    assert_eq!(role_text(&sink.events()), ["user:hi", "reasoning:thinking"]);
    for message in sink.messages() {
        assert!(!message.payload.streaming);
    }
    for message in messages(&sink.events()) {
        assert!(!message.streaming);
        assert_eq!(message.attachments, None, "the bytes are long gone");
        assert_eq!(message.context, None, "composer chips were never in the transcript");
    }
}

/// "the FULL text wins over an elided detail"
#[rt::test]
async fn the_full_text_wins_over_an_elided_detail() {
    // Claude puts the row label in `detail` and the whole message in `data.text`; reading `detail` would replay a truncated conversation.
    let payload = json!({
        "itemType": "user_message", "status": "completed", "detail": "the beginning…",
        "data": { "text": "the beginning, the middle and the end" }
    });
    let Replay { sink, .. } = replay(&[historical("item.completed", payload, Some("turn-1"), Some("u1"))]).await;
    assert_eq!(role_text(&sink.events()), ["user:the beginning, the middle and the end"]);
}

/// "one bubble per prompt, however many items echo it"
#[rt::test]
async fn one_bubble_per_prompt_however_many_items_echo_it() {
    let Replay { sink, .. } = replay(&[
        turn_event("turn.started", json!({})),
        item("user_message", "once", "u1"),
        item("user_message", "once", "u2"),
        turn_event("turn.completed", json!({ "state": "completed" })),
    ])
    .await;
    assert_eq!(role_text(&sink.events()), ["user:once"]);
}

/// "a message the user sent while the turn ran replays as theirs too, after the prompt"
#[rt::test]
async fn a_message_the_user_sent_while_the_turn_ran_replays_as_theirs_too() {
    // Codex keeps a mid-turn steer, or an answer sent while the turn ran, as a second `userMessage` of the same turn; live, each was a bubble.
    let Replay { sink, .. } = replay(&[
        turn_event("turn.started", json!({})),
        item("user_message", "list the paths", "u1"),
        item("assistant_message", "Listing.", "a1"),
        item("user_message", "oh and the agents too", "u2"),
        turn_event("turn.completed", json!({ "state": "completed" })),
    ])
    .await;
    assert_eq!(role_text(&sink.events()), ["user:list the paths", "assistant:Listing.", "user:oh and the agents too"]);
    let settled = sink.of_type(DomainEvent::as_turn_start_requested);
    assert_eq!(settled[0].payload.message_id, "user:u1", "the turn still opens at its prompt");
}

/// "a replayed tool call is still an activity row"
#[rt::test]
async fn a_replayed_tool_call_is_still_an_activity_row() {
    let payload = json!({ "itemType": "command_execution", "status": "completed", "title": "Bash", "detail": "ls" });
    let Replay { sink, .. } = replay(&[historical("item.completed", payload, Some("turn-1"), Some("call-1"))]).await;
    assert_eq!(sink.activity_kinds(), ["tool.completed"]);
    assert_eq!(sink.activities()[0].payload.activity.payload["toolUseId"], "call-1");
}

/// "replaying the same transcript twice rewrites the rows, never duplicates them"
#[rt::test]
async fn replaying_the_same_transcript_twice_rewrites_the_rows() {
    let events = [turn_event("turn.started", json!({})), item("user_message", "hi", "u1")];
    let first = replay(&events).await.sink.events();
    let second = replay(&events).await.sink.events();
    // Ids are derived from the provider's own item ids, so the fold upserts.
    let ids = |events: &[AppendableDomainEvent]| messages(events).iter().map(|message| message.id.clone()).collect::<Vec<_>>();
    assert_eq!(ids(&first), ids(&second));
    assert_eq!(messages(&[first, second].concat()).len(), 1);
}

// E6: a LIVE user_message is never a row

/// "the provider echoing the prompt does not duplicate what /turn appended"
#[rt::test]
async fn the_provider_echoing_the_prompt_does_not_duplicate_what_turn_appended() {
    // Codex echoes the prompt back as an item; `/turn` already appended the user's message, so ingestion must stay silent.
    let on_turn = |item_id: Option<&str>| RuntimeEventOverrides {
        turn_id: Some("turn-1".into()),
        item_id: item_id.map(str::to_owned),
        ..Default::default()
    };
    let echo = json!({ "itemType": "user_message", "status": "completed", "detail": "the prompt" });
    let Replay { sink, .. } =
        replay(&[runtime_event_json("turn.started", json!({}), on_turn(None)), runtime_event_json("item.completed", echo, on_turn(Some("u1")))])
            .await;
    assert_eq!(sink.messages(), []);
}
