//! Port of apps/daemon/src/agent-host/orchestration/v1-residual.test.ts
//!
//! V1 verification residuals owned by W1, plus E2E round 2's R2-2.
//!
//! Every case here pins a behaviour the fix wave *claimed* and the verification found missing, so each one must fail against the pre-fix code, not
//! merely exercise the neighbourhood of the fix (FIX-WAVE §2).
use crate::common::*;
use orq_agent_host_orchestration_1::agent_host::orchestration::errors::is_agent_chat_command_error;
use orq_agent_host_orchestration_4::agent_host::orchestration::orchestrator::ThreadSubscription;

thread_local!(static SEQ: Cell<i64> = const { Cell::new(0) });
fn cmd() -> String {
    SEQ.set(SEQ.get() + 1);
    format!("v1-{}", SEQ.get())
}

/// The first session start's input, as recorded.
fn start_input(host: &TestHost) -> Value {
    let calls = host.adapter.calls.borrow();
    let call = calls.iter().find(|entry| entry.kind == ScriptedCallKind::StartSession).expect("the adapter was never asked to start a session");
    call.detail.clone().unwrap()
}

/// `role: text` of every message in log order, as the timeline renders them.
fn rendered(host: &TestHost, thread_id: &str) -> Vec<String> {
    messages(&log(host, thread_id)).iter().map(|row| format!("{}: {}", row.role.as_str(), row.text)).collect()
}

// R4-6: the OpenCode pool key

/// R4-6: the production start passes the PROJECT, not just the cwd > hands the project root to the adapter, so the pool keys on it
#[rt::test]
async fn hands_the_project_root_to_the_adapter_so_the_pool_keys_on_it() {
    let host = create_test_host(Default::default());
    // A thread opened on a SUBDIRECTORY: the case that spawns a second `opencode serve` for one checkout when the pool falls back to `cwd`.
    let thread_id = host.create_thread(TestThreadInput { cwd: Some("/work/project/packages/ui".into()), ..Default::default() }).await.unwrap();
    command(&host, &thread_id, "turn", json!({ "commandId": cmd(), "input": "go" })).await.unwrap();
    host.settle().await.unwrap();

    let input = start_input(&host);
    assert_eq!(input["projectPath"], "/work/project");
    assert_eq!(input["cwd"], "/work/project/packages/ui");
    host.stop().await.unwrap();
}

// R5-1: §6.3 replay is a read, so it slims

const HUGE: usize = 32_768;

/// One oversized tool row, as ingestion would persist it: full payload on disk.
fn translate_big_tool_row(event: &RuntimeEvent) -> Vec<DomainEvent> {
    let event = to_value(event);
    if event["type"] != "item.completed" {
        return vec![];
    }
    let at = event["createdAt"].as_str().unwrap();
    let row = json!({
        "id": "act-big", "activityKind": "tool.completed", "summary": "a big command", "turnId": event["turnId"],
        "payload": { "itemType": "command_execution", "status": "completed", "output": "x".repeat(HUGE) },
    });
    vec![activity_event(&format!("d-{}", event["eventId"].as_str().unwrap()), event["threadId"].as_str().unwrap(), at, row)]
}

/// R5-1: a reconnect replay is slimmed like every other read > does not ship the full persisted tool payload on the replay branch
#[rt::test]
async fn does_not_ship_the_full_persisted_tool_payload_on_the_replay_branch() {
    let host = create_test_host(Default::default());
    host.ingestion.translate.set(Rc::new(translate_big_tool_row));
    let thread_id = host.create_thread(Default::default()).await.unwrap();
    command(&host, &thread_id, "turn", json!({ "commandId": cmd(), "input": "go" })).await.unwrap();
    host.settle().await.unwrap();
    let before = log(&host, &thread_id).len() as i64;

    let consumed = host.orchestrator.consume(host.adapter.clone());
    let turn_id = host.adapter.turn_ids.borrow()[0].clone();
    host.adapter.emit(runtime_event(json!({
        "eventId": "big-1", "threadId": thread_id, "createdAt": host.clock.now_iso(), "turnId": turn_id, "itemId": "item-big", "type": "item.completed",
        "payload": { "itemType": "command_execution", "status": "completed", "output": "x".repeat(HUGE) },
    })));
    host.adapter.close();
    consumed.await;
    host.settle().await.unwrap();

    let appended: Vec<_> = log(&host, &thread_id).into_iter().filter(|event| event.seq > before && event.as_activity_appended().is_some()).collect();
    assert_eq!(appended.len(), 1, "the oversized row is on disk in full");
    assert!(rt::json::stringify(&to_value(&appended)).len() > HUGE);

    // The §6.3 replay branch: what a reconnecting stream and `GET …/thread?after=` both take. It shipped the row verbatim, `truncated` unset, so the
    // client could never offer "load full output" for it.
    let read = host.orchestrator.read_thread(&thread_id, Some(before), Default::default()).await.unwrap();
    let ThreadReadResponse::Events { events: replayed, .. } = read else { panic!("the range is small enough to replay") };
    let wire = rt::json::stringify(&to_value(&replayed)).len();
    assert!(wire < HUGE, "a 32 KiB payload must not ship whole on a reconnect (got {wire} bytes)");
    let activity = replayed.iter().find_map(|event| event.as_activity_appended()).expect("the row is still replayed: slimmed, not dropped");
    assert_eq!(to_value(&activity.payload.activity.payload)["truncated"], true, "and it says so, so the UI can offer the full read");
    host.stop().await.unwrap();
}

// R2-7: the refusal must precede the commit

/// R2-7: a blocked provider command is refused before it is committed > refuses Grok's /always-approve with 400 and appends nothing
#[rt::test]
async fn refuses_groks_always_approve_with_400_and_appends_nothing() {
    let host = create_test_host(TestHostOptions { adapters: adapters(&[&scripted(AgentAdapterId::Grok)]), ..Default::default() });
    let thread_id = host.create_thread(TestThreadInput { ref_id: Some("grok".into()), ..Default::default() }).await.unwrap();
    let before = log(&host, &thread_id).len();

    let error = command(&host, &thread_id, "turn", json!({ "commandId": cmd(), "input": "/always-approve" })).await.unwrap_err();
    assert!(is_agent_chat_command_error(&error));
    assert_eq!(error.downcast_ref::<AgentChatCommandError>().unwrap().code, AgentChatErrorCode::InvalidCommand);
    host.settle().await.unwrap();

    assert_eq!(log(&host, &thread_id).len(), before, "the user's message must not be on disk: the whole point of refusing early");
    assert_eq!(rendered(&host, &thread_id).len(), 0, "nothing rendered, so there is no bubble the user cannot take back");
    // An ordinary turn on the same thread still works.
    command(&host, &thread_id, "turn", json!({ "commandId": cmd(), "input": "hello" })).await.unwrap();
    host.settle().await.unwrap();
    assert_eq!(rendered(&host, &thread_id).len(), 1);
    host.stop().await.unwrap();
}

/// R2-7: a blocked provider command is refused before it is committed > leaves the same text alone on another provider
#[rt::test]
async fn leaves_the_same_text_alone_on_another_provider() {
    let host = create_test_host(Default::default());
    let thread_id = host.create_thread(Default::default()).await.unwrap();
    command(&host, &thread_id, "turn", json!({ "commandId": cmd(), "input": "/always-approve" })).await.unwrap();
    host.settle().await.unwrap();
    assert_eq!(rendered(&host, &thread_id).len(), 1, "only Grok blocks it (§4.6.5(c))");
    host.stop().await.unwrap();
}

// E2E round 2, R2-2: history lands eagerly, and in the right order

fn old_turn(id: &str, question: &str, answer: &str) -> Value {
    json!({ "id": id, "items": [{ "role": "user", "text": question }, { "role": "assistant", "text": answer }] })
}
fn thread_snapshot(turns: Vec<Value>) -> ThreadSnapshot {
    serde_json::from_value(json!({ "threadId": "thread-1", "turns": turns })).unwrap()
}
fn resumed() -> ThreadSnapshot {
    thread_snapshot(vec![old_turn("old-1", "Remember this token: KIWI-3355", "OK")])
}

/// Missing or bad adapter timestamps (`not a date`) are placed before this thread's own rows.
fn history_events(snapshot: &ThreadSnapshot, created_at: &str) -> Vec<Value> {
    let snapshot = to_value(snapshot);
    let mut out = vec![];
    for turn in snapshot["turns"].as_array().unwrap() {
        let id = turn["id"].as_str().unwrap();
        let mut push = |event_id: String, item_id: Option<String>, r#type: &str, payload: Value| {
            let mut event = json!({
                "eventId": event_id, "threadId": "thread-1", "createdAt": created_at, "turnId": id, "type": r#type, "payload": payload,
                "raw": { "source": HISTORICAL_RAW_SOURCE, "payload": null },
            });
            if let Some(item_id) = item_id {
                event["itemId"] = json!(item_id);
            }
            out.push(event);
        };
        push(format!("h-{id}-start"), None, "turn.started", json!({}));
        for (index, item) in turn["items"].as_array().unwrap().iter().enumerate() {
            let (event_id, text) = (format!("h-{id}-{index}"), &item["text"]);
            let item_type = if item["role"] == "user" { "user_message" } else { "assistant_message" };
            let payload = json!({ "itemType": item_type, "status": "completed", "title": text, "detail": text });
            push(event_id.clone(), Some(event_id), "item.completed", payload);
        }
        push(format!("h-{id}-end"), None, "turn.completed", json!({ "state": "completed", "tokenUsage": { "usageStatus": "unavailable" } }));
    }
    out
}

/// Ingestion is faked in this harness, so a projected `item.completed` only reaches the log if the test says what it becomes. This mirrors what the
/// real ingestion does with a historical message item, and nothing more.
fn translate_history_messages(event: &RuntimeEvent) -> Vec<DomainEvent> {
    let event = to_value(event);
    if event["type"] != "item.completed" {
        return vec![];
    }
    let role = match event["payload"]["itemType"].as_str() {
        Some("user_message") => "user",
        Some("assistant_message") => "assistant",
        _ => return vec![],
    };
    let text = |value: &Value| value.as_str().unwrap().to_owned();
    let message = json!({
        "messageId": event.get("itemId").unwrap_or(&event["eventId"]), "role": role, "text": event["payload"]["detail"].as_str().unwrap_or(""),
        "streaming": false, "turnId": event["turnId"],
    });
    vec![domain_event(&format!("d-{}", text(&event["eventId"])), &text(&event["threadId"]), &text(&event["createdAt"]), "thread.message-sent", message)]
}

/// A host whose Claude replays `history` as `events` says.
fn resuming_host(history: ThreadSnapshot, events: impl Fn(&ThreadSnapshot) -> Vec<Value> + 'static) -> TestHost {
    let claude = create_scripted_adapter(ScriptedAdapterOptions {
        id: Some(AgentAdapterId::Claude),
        history: Some(history),
        project_history: Some(Rc::new(move |snapshot| Ok(events(snapshot).into_iter().map(runtime_event).collect()))),
        ..Default::default()
    });
    let host = create_test_host(TestHostOptions { adapters: adapters(&[&claude]), ..Default::default() });
    host.ingestion.translate.set(Rc::new(translate_history_messages));
    host
}
fn resuming(conversation_id: &str) -> TestThreadInput {
    TestThreadInput { resume: serde_json::from_value(json!({ "home": "account", "conversationId": conversation_id })).unwrap(), ..Default::default() }
}

/// E2E R2-2: a resumed tab fills itself, above the new prompt > projects history on CREATE, without waiting for a turn
#[rt::test]
async fn projects_history_on_create_without_waiting_for_a_turn() {
    let host = resuming_host(resumed(), |snapshot| history_events(snapshot, "2000-01-01T00:00:00.000Z"));
    let thread_id = host.create_thread(resuming("conv-1")).await.unwrap();
    // No `/turn`: this is a tab that was opened and not typed into. Before the fix, `project_history_if_empty` ran from the lazy `ensure_session`, so
    // this read nothing at all and the tab stayed blank until the user typed.
    host.settle().await.unwrap();

    let texts: Vec<_> = messages(&log(&host, &thread_id)).into_iter().map(|row| row.text).collect();
    assert_eq!(texts, ["Remember this token: KIWI-3355", "OK"], "the tab is not blank before the user types");
    let events = log(&host, &thread_id);
    let mut historical = events.iter().filter(|event| event.as_message_sent().is_some());
    assert!(historical.all(|event| event.occurred_at == "2000-01-01T00:00:00.000Z"));
    host.stop().await.unwrap();
}

/// E2E R2-2: a resumed tab fills itself, above the new prompt > orders the old conversation ABOVE the new prompt
#[rt::test]
async fn orders_the_old_conversation_above_the_new_prompt() {
    let host = resuming_host(resumed(), |snapshot| {
        let mut events = history_events(snapshot, "not a date");
        events[2]["createdAt"] = json!("2099-01-01T00:00:00.000Z");
        events
    });
    let thread_id = host.create_thread(resuming("conv-2")).await.unwrap();
    host.settle().await.unwrap();
    command(&host, &thread_id, "turn", json!({ "commandId": cmd(), "input": "What was the token?" })).await.unwrap();
    host.settle().await.unwrap();

    assert_eq!(
        rendered(&host, &thread_id),
        ["user: Remember this token: KIWI-3355", "assistant: OK", "user: What was the token?"],
        "old prompt, old answer, new prompt: not new prompt first"
    );
    // …and the replayed rows do not claim to have happened after it.
    let rows: Vec<_> = log(&host, &thread_id).into_iter().filter(|event| event.as_message_sent().is_some()).collect();
    let created = host.store.heads.borrow()[&thread_id].created_at.clone();
    let ms = |at: &str| rt::date::parse_ms(at).unwrap();
    assert!(
        rows[..2].iter().all(|event| ms(&event.occurred_at) < ms(&created)),
        "history is stamped before the thread was created, so a time sort agrees with the log"
    );
    host.stop().await.unwrap();
}

/// E2E R2-2: a resumed tab fills itself, above the new prompt > imports a long history and tells the tab how far it is
#[rt::test]
async fn imports_a_long_history_and_tells_the_tab_how_far_it_is() {
    // Four runtime events per turn: just over the 500-event import chunk.
    let turns = (0..126).map(|index| old_turn(&format!("long-{index}"), &format!("question {index}"), &format!("answer {index}"))).collect();
    let host = resuming_host(thread_snapshot(turns), |snapshot| history_events(snapshot, "not a date"));
    // Held until the test is subscribed, so it sees the whole replay.
    let gate = Deferred::<()>::new();
    let (held, original) = (gate.clone(), host.adapter.original());
    host.adapter.overrides.read_thread.set(Rc::new(move |thread_id| {
        let (gate, original, thread_id) = (held.promise(), original.clone(), thread_id.to_owned());
        rt::spawn(async move {
            gate.await;
            original.read_thread(&thread_id).await
        })
    }));
    let thread_id = host.create_thread(resuming("conv-long")).await.unwrap();
    let progress = Rc::<RefCell<Vec<HistoryImportProgress>>>::default();
    let steps = progress.clone();
    host.orchestrator
        .subscribe(&thread_id, ThreadSubscription { on_events: Rc::new(|_| {}), on_history_import: Some(Rc::new(move |step| steps.borrow_mut().push(step))) })
        .await
        .unwrap();
    gate.resolve(());
    host.settle().await.unwrap();

    let landed = messages(&log(&host, &thread_id));
    assert_eq!(landed.len(), 252, "every message landed, in order");
    assert_eq!(landed[251].text, "answer 125");
    let progress = progress.borrow();
    assert_eq!(progress[0].phase, HistoryImportPhase::Reading, "the screen is up before the history is read");
    let importing: Vec<_> = progress.iter().filter(|step| step.phase == HistoryImportPhase::Importing).collect();
    assert!(importing.len() > 1, "progress moves during the import");
    assert!(importing.iter().all(|step| step.total == Some(504)));
    assert_eq!(progress.last(), Some(&HistoryImportProgress { phase: HistoryImportPhase::Done, done: 504, total: Some(504) }));
    host.stop().await.unwrap();
}
