//! Port of apps/daemon/src/agent-host/orchestration/orchestrator.test.ts
use crate::support::*;
use ScriptedCallKind::{
    BackgroundTasks, Compact, InterruptTurn, PrepareUserEnd, RespondToApproval, RespondToUserInput, RollbackThread, SendTurn, StartSession,
    StopSession, StopTask, SweepEndedSession,
};
use async_trait::async_trait;
use indexmap::IndexMap;
use orq_agent_host_1::agent_host::services::{AppendableDomainEvent, AttachmentPutInput, Ingestion, ThreadStore, UpsertSessionBindingInput};
use orq_agent_host_boxes_1::agent_host::adapter::{AgentAdapter, RuntimeEventStream, SendTurnInput, SendTurnResult, StopSessionOptions};
use orq_agent_host_index_1::agent_host::index::testing::OverriddenThreadIndex;
use orq_agent_host_index_1::agent_host::index::{
    IndexCoverage, ThreadIndex, ThreadIndexOptions, create_thread_index, create_unavailable_thread_index,
};
use orq_agent_host_ingestion_2::agent_host::ingestion::test_harness::{RuntimeEventOverrides, runtime_event_json};
use orq_agent_host_ingestion_2::agent_host::ingestion::{IngestionOptions, PlaceholderCheckpointInput, create_ingestion};
use orq_agent_host_orchestration_3::agent_host::orchestration::fold_ops::apply_events_chunked;
use orq_agent_host_orchestration_4::agent_host::orchestration::orchestrator::{ThreadReadOptions, TurnStartedInput, UpdateThreadInput};
use orq_agent_host_support_1::agent_host::host_protocol::HostThreadServerPool;
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    ACTIVITY_RETENTION_LIMIT, ACTIVITY_RETENTION_SLACK, APPROVAL_ALREADY_ANSWERED_REASON, APPROVAL_ARRIVED_REASON, AccountHomeKind,
    AdapterCapabilities, AgentAdapterId, AgentRowsMode, HISTORICAL_RAW_SOURCE, HistoryCursor, InteractionMode, ProviderSessionBindingPatch,
    QUESTION_ALREADY_ANSWERED_REASON,
    REDIRECT_COMPACT_REASON, RuntimeEvent, SUBAGENT_FEEDBACK_ATTACHMENTS_REASON, ThreadHistoryQuery, ThreadReadWindow, ThreadSearchQuery,
    ThreadSnapshotPayload, create_empty_thread_state, current_interaction_mode, decode_history_cursor, encode_history_cursor,
};
use orq_agent_host_store_1::agent_host::store::{ThreadStoreOptions, create_thread_store};
use rt::fs::sync;
use rt::testing::{TempDir, temp_dir};
use rt::{Deferred, Error, Promise, Result};
use sqlite::Database;
use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::rc::Rc;

/// A question, as ingestion writes it. A dismissible one is a message-mode one.
async fn open_question(host: &TestHost, request_id: &str, dismissible: bool, turn_id: Option<&str>, thread_id: &str) {
    let mut payload = json!({
        "requestId": request_id, "dismissible": dismissible,
        "questions": [{ "id": "Which branch?", "header": "Branch", "question": "Which branch?", "options": [] }],
    });
    if dismissible {
        payload["responseMode"] = json!("message");
    }
    let more = json!({ "payload": payload, "turnId": turn_id });
    let row = activity(host, &format!("question:{request_id}"), "approval", "user-input.requested", "Which branch?", more);
    push_activity(host, thread_id, row).await;
}

#[derive(Clone, Copy, PartialEq)]
enum Card {
    Approval,
    Question,
}

/// The adapter's own resolution of a request, as ingestion appends it.
async fn adapter_resolution(host: &TestHost, request_id: &str, card: Card, payload: Value, thread_id: &str) {
    let n = next();
    let mut resolved = json!({ "requestId": request_id });
    resolved.as_object_mut().unwrap().extend(payload.as_object().unwrap().clone());
    let (tone, kind, summary) = match card {
        Card::Approval => ("approval", "approval.resolved", "Approval resolved"),
        Card::Question => ("info", "user-input.resolved", "User input submitted"),
    };
    let row = activity(host, &format!("adapter-resolved-{n}"), tone, kind, summary, json!({ "payload": resolved }));
    let mut event = sink_event(host, thread_id, &format!("ingest-resolved-{n}"), "thread.activity-appended", json!({ "activity": row }));
    event.metadata = rt::json::from_value(json!({ "requestId": request_id })).unwrap();
    host.orchestrator.ingestion_sink(thread_id, vec![event]).await.unwrap();
}

/// The persisted resolutions of one request, in log order.
fn closing_rows(host: &TestHost, request_id: &str) -> Vec<Value> {
    let closes = |row: &Value| row["activityKind"] == "approval.resolved" || row["activityKind"] == "user-input.resolved";
    activities(host, "thread-1").into_iter().filter(|row| closes(row) && row["payload"]["requestId"] == request_id).collect()
}

fn starts(host: &TestHost) -> usize {
    count_calls(&host.adapter, StartSession)
}
fn sends(host: &TestHost) -> usize {
    count_calls(&host.adapter, SendTurn)
}
/// The user's messages and the host's, in log order.
fn messages(host: &TestHost, thread_id: &str) -> Vec<Value> {
    events(host, thread_id, "thread.message-sent")
}
async fn typed_snapshot(host: &TestHost, thread_id: &str) -> Rc<ThreadSnapshotPayload> {
    snapshot_with(host, thread_id, Default::default()).await
}
fn mode_of(thread: &ThreadSnapshotPayload) -> InteractionMode {
    current_interaction_mode(thread.head.session.active_turn_id.as_deref(), &thread.turns, &thread.items)
}
/// End the adapter's stream, let the host's loop end with it, then stop the host.
async fn finish(host: &TestHost, consumed: Promise<()>) {
    host.adapter.close();
    consumed.await;
    stop(host).await;
}

// commands

/// "a turn persists the user message, opens a pending turn and sends it"
#[rt::test]
async fn a_turn_persists_the_message_opens_a_turn_and_sends_it() {
    let host = test_host();
    let id = thread(&host).await;
    assert!(turn(&host, &id, "hello").await > 0);
    let thread = snapshot(&host, &id).await;
    assert!(list(&thread["items"]).iter().any(|item| item["kind"] == "message" && item["role"] == "user" && item["text"] == "hello"));
    assert_eq!(list(&thread["turns"]).last().unwrap()["state"], "running");
    assert_eq!(last_turn(&host.adapter)["input"], "hello");
    assert_eq!(starts(&host), 1);
    stop(&host).await;
}

/// "never rewrites the turn text of a slash invocation "
#[rt::test]
async fn never_rewrites_the_text_of_a_slash_invocation() {
    let host = test_host();
    let id = thread(&host).await;
    turn(&host, &id, "/review src/index.ts").await;
    assert_eq!(last_turn(&host.adapter)["input"], "/review src/index.ts");
    stop(&host).await;
}

/// "rejects an unknown approval decision"
#[rt::test]
async fn rejects_an_unknown_approval_decision() {
    let host = test_host();
    let id = thread(&host).await;
    refused(command(&host, &id, "approval", json!({ "requestId": "r1", "decision": "maybe" })).await, "INVALID_COMMAND");
    stop(&host).await;
}

/// "answers THREAD_NOT_FOUND for an unknown thread"
#[rt::test]
async fn answers_thread_not_found_for_an_unknown_thread() {
    let host = test_host();
    let refusal = refused(command(&host, "nope", "turn", json!({ "input": "hi" })).await, "THREAD_NOT_FOUND");
    assert_eq!(refusal.status(), 404);
    stop(&host).await;
}

/// "ifReady defers a steer when an approval opened before the post and accepts the same command after resolution"
#[rt::test]
async fn if_ready_defers_a_steer_while_an_approval_is_open() {
    let host = test_host();
    let id = thread(&host).await;
    turn(&host, &id, "first").await;
    open_approval(&host, "pending", &id).await;
    let message = json!({ "commandId": cmd(), "input": "update from CI", "ifReady": true });
    refused(command(&host, &id, "turn", message.clone()).await, "TURN_NOT_IDLE");
    adapter_resolution(&host, "pending", Card::Approval, json!({ "decision": "accept", "requestKind": "command" }), &id).await;
    send(&host, &id, "turn", message.clone()).await;
    settle(&host).await;
    assert_eq!(last_turn(&host.adapter)["input"], message["input"]);
    let sent = messages(&host, &id).into_iter().find(|event| event["commandId"] == message["commandId"]).unwrap();
    assert_eq!(sent["payload"]["turnId"], turn_id(&host.adapter, 0));
    stop(&host).await;
}

/// "steering reuses the active turn and opens no second turn row"
#[rt::test]
async fn steering_reuses_the_active_turn() {
    let host = test_host();
    let id = thread(&host).await;
    turn(&host, &id, "first").await;
    turn(&host, &id, "steer").await;
    assert_eq!(events(&host, &id, "thread.turn-start-requested").len(), 1, "steering does not open a second turn");
    assert_eq!(sends(&host), 2);
    assert_eq!(starts(&host), 1);
    stop(&host).await;
}

/// "a steer records its own interaction mode on its message: a default turn steered into plan plans"
#[rt::test]
async fn a_steer_records_its_own_interaction_mode() {
    let host = test_host();
    // A real adapter answers a steer with the turn it steers; the scripted one mints a new id.
    let original = host.adapter.original();
    let steered: Rc<RefCell<Option<String>>> = Rc::default();
    host.adapter.overrides.send_turn.set(Rc::new(move |input: SendTurnInput| {
        let (original, steered) = (original.clone(), steered.clone());
        rt::spawn(async move {
            let result = original.send_turn(input).await?;
            let turn_id = steered.borrow_mut().get_or_insert(result.turn_id).clone();
            Ok(SendTurnResult { turn_id, ..result })
        })
    }));
    let id = thread(&host).await;
    turn(&host, &id, "first").await;
    assert_eq!(mode_of(&*typed_snapshot(&host, &id).await), InteractionMode::Default);

    send(&host, &id, "turn", json!({ "input": "now plan it", "interactionMode": "plan" })).await;
    settle(&host).await;
    let users: Vec<Value> = messages(&host, &id).into_iter().filter(|event| event["payload"]["role"] == "user").collect();
    let words: Vec<_> = users.iter().map(|event| (text(&event["payload"]["text"]), event["payload"].get("interactionMode"))).collect();
    assert_eq!(
        words,
        [("first", None), ("now plan it", Some(&json!("plan")))],
        "a new turn's mode stays on its turn-start-requested; the steer's is on its message"
    );
    assert_eq!(details(&host.adapter, SendTurn)[1]["interactionMode"], "plan", "the adapter got the steer's mode");
    let planning = typed_snapshot(&host, &id).await;
    assert_eq!(planning.turns.len(), 1, "still the one turn");
    assert_eq!(planning.turns[0].interaction_mode, Some(InteractionMode::Default), "the turn itself started in default");
    assert_eq!(mode_of(&planning), InteractionMode::Plan, "read as planning");

    // Steered back: the latest word wins.
    send(&host, &id, "turn", json!({ "input": "go ahead", "interactionMode": "default" })).await;
    settle(&host).await;
    assert_eq!(mode_of(&*typed_snapshot(&host, &id).await), InteractionMode::Default);
    stop(&host).await;
}

/// "dismiss closes a dismissible question and refuses a native one"
#[rt::test]
async fn dismiss_closes_a_dismissible_question_only() {
    let host = test_host();
    let id = thread(&host).await;
    open_question(&host, "q-async", true, None, &id).await;
    open_question(&host, "q-native", false, None, &id).await;
    send(&host, &id, "dismiss", json!({ "requestId": "q-async" })).await;
    settle(&host).await;
    let rows = activities(&host, &id);
    let dismissal = rows.iter().find(|row| row["id"] == "async-dismiss:q-async").expect("the deterministic dismissal row is appended");
    assert_eq!(dismissal["tone"], "info");
    assert_eq!(dismissal["activityKind"], "user-input.resolved");
    // The agent is not messaged.
    assert_eq!(count_calls(&host.adapter, RespondToUserInput), 0);
    refused(command(&host, &id, "dismiss", json!({ "requestId": "q-native" })).await, "COMMAND_REJECTED");
    refused(command(&host, &id, "dismiss", json!({ "requestId": "q-async" })).await, "COMMAND_REJECTED");
    stop(&host).await;
}

// receipts

/// "replays the recorded sequence for a repeated commandId"
#[rt::test]
async fn replays_the_recorded_sequence_for_a_repeated_command_id() {
    let host = test_host();
    let id = thread(&host).await;
    let body = json!({ "commandId": cmd(), "input": "hello" });
    let first = send(&host, &id, "turn", body.clone()).await;
    settle(&host).await;
    let second = send(&host, &id, "turn", body).await;
    settle(&host).await;
    assert_eq!(second, first);
    assert_eq!(sends(&host), 1);
    stop(&host).await;
}

/// "a commandId recorded against another thread is COMMAND_ID_CONFLICT"
#[rt::test]
async fn a_command_id_of_another_thread_is_a_conflict() {
    let host = test_host();
    thread_named(&host, "thread-1").await;
    thread_named(&host, "thread-2").await;
    let body = json!({ "commandId": cmd(), "input": "hello" });
    send(&host, "thread-1", "turn", body.clone()).await;
    settle(&host).await;
    assert_eq!(refused(command(&host, "thread-2", "turn", body).await, "COMMAND_ID_CONFLICT").status(), 409);
    stop(&host).await;
}

/// "a rejected commandId replays the rejection instead of retrying"
#[rt::test]
async fn a_rejected_command_id_replays_the_rejection() {
    let host = test_host();
    let id = thread(&host).await;
    let command_id = cmd();
    refused(command(&host, &id, "turn", json!({ "commandId": command_id, "input": "" })).await, "INVALID_COMMAND");
    // The retry must not turn a validation failure into a second attempt.
    refused(command(&host, &id, "turn", json!({ "commandId": command_id, "input": "now valid" })).await, "INVALID_COMMAND");
    assert_eq!(sends(&host), 0);
    stop(&host).await;
}

// approvals

/// "a provider rejection records an approval failure after accepting the command"
#[rt::test]
async fn a_provider_rejection_records_an_approval_failure() {
    let host = test_host();
    let id = thread(&host).await;
    send(&host, &id, "turn", json!({ "input": "go" })).await;
    open_approval(&host, "req-1", &id).await;
    settle(&host).await;
    host.adapter.fail_next(ScriptedFailure::Approval, Error::new("request already resolved"));
    let seq = send(&host, &id, "approval", json!({ "requestId": "req-1", "decision": "accept" })).await;
    settle(&host).await;
    assert!(seq > 0);
    let failures = rows(&host, &id, "provider.approval.respond.failed");
    assert_eq!(failures.len(), 1);
    assert_eq!(failures[0]["tone"], "error");
    stop(&host).await;
}

/// "an approval with no live session appends a failure row, not an HTTP error"
#[rt::test]
async fn an_approval_with_no_live_session_appends_a_failure_row() {
    let host = test_host();
    let id = thread(&host).await;
    let seq = send(&host, &id, "approval", json!({ "requestId": "req-x", "decision": "accept" })).await;
    settle(&host).await;
    assert!(seq > 0);
    assert_eq!(rows(&host, &id, "provider.approval.respond.failed").len(), 1);
    stop(&host).await;
}

// a request the host closed itself keeps one closing row
//
// A Stop writes its own "Request cancelled" / "Question cancelled" row and hands the adapter the cancel; every adapter answers it and reports the
// resolution, which ingestion wrote as a second row, "Approval resolved" or "User input submitted", saying someone answered.

/// "a Stop's cancel is one row: the adapter's own report of it is not written"
#[rt::test]
async fn a_stops_cancel_is_one_row() {
    let host = test_host();
    let id = thread(&host).await;
    send(&host, &id, "turn", json!({ "input": "go" })).await;
    open_approval(&host, "req-1", &id).await;
    open_question(&host, "q-1", false, None, &id).await;
    settle(&host).await;

    send(&host, &id, "interrupt", json!({})).await;
    settle(&host).await;
    // The adapter still answers the provider: the host handed it the cancel.
    let answers: Vec<Value> = host
        .adapter
        .calls
        .borrow()
        .iter()
        .filter(|call| matches!(call.kind, RespondToApproval | RespondToUserInput))
        .map(|call| call.detail.clone().unwrap())
        .collect();
    assert_eq!(
        answers,
        [
            json!({ "requestId": "req-1", "decision": "cancel" }),
            // The host's cancel, flagged: `{}` alone reads as a user's empty answer to an adapter whose provider has a cancel of its own (Grok's).
            json!({ "requestId": "q-1", "answers": {}, "cancel": true }),
        ]
    );
    adapter_resolution(&host, "req-1", Card::Approval, json!({ "decision": "cancel", "requestKind": "command" }), &id).await;
    adapter_resolution(&host, "q-1", Card::Question, json!({ "answers": {} }), &id).await;
    settle(&host).await;

    assert_eq!(closing_rows(&host, "req-1").len(), 1);
    assert_eq!(closing_rows(&host, "q-1").len(), 1);
    assert_eq!(summary(&host, &id)["hasPendingApprovals"], false);
    stop(&host).await;
}

/// "a turn end's dismissal is the question's one row: a cancellation the adapter reports later is not written"
#[rt::test]
async fn a_turn_ends_dismissal_is_the_questions_one_row() {
    let host = test_host();
    let id = thread(&host).await;
    let consumed = host.orchestrator.consume(host.adapter.clone());
    turn(&host, &id, "go").await;
    let turn_id = text(&summary(&host, &id)["latestTurn"]["turnId"]).to_owned();
    open_question(&host, "q-stranded", false, Some(&turn_id), &id).await;
    settle(&host).await;
    emit(&host, &id, "turn.completed", json!({ "turnId": turn_id, "payload": { "state": "completed" } }));
    settle(&host).await;

    // The provider's request died with the turn; the adapter settles it later: when the server says so, or at the next Stop.
    adapter_resolution(&host, "q-stranded", Card::Question, json!({ "answers": {} }), &id).await;
    settle(&host).await;
    assert_eq!(closing_rows(&host, "q-stranded").len(), 1);
    assert_eq!(summary(&host, &id)["hasPendingUserInput"], false);
    finish(&host, consumed).await;
}

/// "a real answer racing the Stop keeps its row: only a cancellation repeats the host's"
#[rt::test]
async fn a_real_answer_racing_the_stop_keeps_its_row() {
    let host = test_host();
    let id = thread(&host).await;
    send(&host, &id, "turn", json!({ "input": "go" })).await;
    open_approval(&host, "req-2", &id).await;
    settle(&host).await;
    send(&host, &id, "interrupt", json!({})).await;
    settle(&host).await;
    // The user's accept reached the provider first; its report lands after the host's cancel.
    adapter_resolution(&host, "req-2", Card::Approval, json!({ "decision": "accept", "requestKind": "command" }), &id).await;
    settle(&host).await;
    assert_eq!(pluck(&closing_rows(&host, "req-2"), "/payload/decision"), ["cancel", "accept"]);
    stop(&host).await;
}

/// "a new request reusing the id is not the host's closure: its own cancellation is written"
///
/// Request ids may be recycled (`pending.rs`): the host's closure of the old one must not swallow the new one's end.
#[rt::test]
async fn a_new_request_reusing_the_id_keeps_its_own_cancellation() {
    let host = test_host();
    let id = thread(&host).await;
    send(&host, &id, "turn", json!({ "input": "go" })).await;
    open_approval(&host, "req-3", &id).await;
    settle(&host).await;
    send(&host, &id, "interrupt", json!({})).await;
    settle(&host).await;

    host.clock.advance(1_000);
    let more = json!({ "payload": { "requestId": "req-3", "requestKind": "command" } });
    let again = activity(&host, "approval:req-3:again", "approval", "approval.requested", "Run a command?", more);
    push_activity(&host, &id, again).await;
    settle(&host).await;
    assert_eq!(summary(&host, &id)["hasPendingApprovals"], true, "the new request is open");
    host.clock.advance(1_000);
    adapter_resolution(&host, "req-3", Card::Approval, json!({ "decision": "cancel", "requestKind": "command" }), &id).await;
    settle(&host).await;
    assert_eq!(closing_rows(&host, "req-3").len(), 2, "the host's closure of the old one, and the new one's own");
    assert_eq!(summary(&host, &id)["hasPendingApprovals"], false);
    stop(&host).await;
}

/// Advance the event clock and the timers by the same elapsed duration.
async fn advance(host: &TestHost, ms: i64) {
    host.clock.advance(ms);
    rt::time::advance(ms as _).await;
    settle(host).await;
}

/// The adapter's stream as the host consumes it, and a way to emit onto it and wait until the host has HANDLED what was emitted: the consume loop
/// pulls an event only once the one before is fully handled, and `settle()` does not wait for that loop.
struct Consumed {
    host: TestHost,
    thread_id: String,
    handled: Rc<Cell<usize>>,
    emitted: Cell<usize>,
    consumed: Promise<()>,
}
struct CountingStream {
    source: Rc<dyn RuntimeEventStream>,
    pulled: Cell<bool>,
    handled: Rc<Cell<usize>>,
}
#[async_trait(?Send)]
impl RuntimeEventStream for CountingStream {
    async fn next(&self) -> Result<Option<RuntimeEvent>> {
        if self.pulled.take() {
            self.handled.set(self.handled.get() + 1);
        }
        let event = self.source.next().await?;
        self.pulled.set(event.is_some());
        Ok(event)
    }
}
impl Consumed {
    fn new(host: &TestHost, thread_id: &str) -> Self {
        let handled: Rc<Cell<usize>> = Rc::default();
        let adapter = host.adapter.original();
        let stream = CountingStream { source: host.adapter.events(), pulled: Cell::default(), handled: handled.clone() };
        adapter.overrides.events.set(Rc::new(stream));
        let consumed = host.orchestrator.consume(adapter);
        Self { host: host.clone(), thread_id: thread_id.to_owned(), handled, emitted: Cell::default(), consumed }
    }
    async fn wait_for(&self, handled: usize) {
        for _ in 0..10_000 {
            if self.handled.get() >= handled {
                break;
            }
            immediate().await;
        }
    }
    async fn emit(&self, r#type: &str, more: Value) {
        self.emitted.set(self.emitted.get() + 1);
        emit(&self.host, &self.thread_id, r#type, more);
        // Handled once the loop asks for the next: emit one more, never waited on.
        self.wait_for(self.emitted.get() - 1).await;
    }
    async fn handled_all(&self) {
        self.wait_for(self.emitted.get()).await;
        assert_eq!(self.handled.get(), self.emitted.get(), "the host handled every event emitted");
        settle(&self.host).await;
    }
    async fn finish(self) {
        finish(&self.host, self.consumed).await;
    }
}

// a card waiting on the user is never a stall

/// "a question an earlier turn raised keeps a turn the provider started from being cancelled; closed, a quiet turn is"
#[rt::test(paused)]
async fn a_question_of_an_earlier_turn_keeps_a_quiet_turn_alive() {
    let host = test_host();
    let id = thread(&host).await;
    let stream = Consumed::new(&host, &id);
    let cancel_rows = || rows(&host, &id, "runtime.error");
    turn(&host, &id, "go").await;
    let first = turn_id(&host.adapter, 0);

    stream.emit("turn.started", json!({ "turnId": first })).await;
    // A question whose asker outlives the turn (a subagent's own, or one the CLI's waiting prompt asked) rides no turn, so its turn's end cannot sweep
    // it. Its row, as ingestion writes it; its runtime event, as the watchdog sees it.
    open_question(&host, "q-late", false, None, &id).await;
    stream.emit("user-input.requested", json!({ "requestId": "q-late", "payload": { "questions": [], "dismissible": false } })).await;
    stream.emit("turn.completed", json!({ "turnId": first, "payload": { "state": "completed" } })).await;
    stream.handled_all().await;
    assert_eq!(summary(&host, &id)["hasPendingUserInput"], true, "the card outlives its turn");

    // The provider starts a turn of its own (a wake), which then goes quiet.
    stream.emit("turn.started", json!({ "turnId": "turn-wake" })).await;
    stream.emit("content.delta", json!({ "turnId": "turn-wake", "payload": { "streamKind": "assistant_text", "delta": "…" } })).await;
    stream.handled_all().await;
    advance(&host, 10 * 60_000).await;
    advance(&host, 10 * 60_000).await;
    assert_eq!(count_calls(&host.adapter, InterruptTurn), 0, "a card waiting on the user is never a stall");
    assert!(cancel_rows().is_empty());
    assert_eq!(summary(&host, &id)["hasPendingUserInput"], true, "the card is still the user's");

    // Answered, and the turn stays quiet: now it is a stall.
    let answers = json!({ "answers": { "Which branch?": "main" } });
    send(&host, &id, "answer", json!({ "requestId": "q-late", "answers": answers["answers"] })).await;
    adapter_resolution(&host, "q-late", Card::Question, answers.clone(), &id).await;
    stream.emit("user-input.resolved", json!({ "requestId": "q-late", "payload": answers })).await;
    stream.handled_all().await;
    assert_eq!(summary(&host, &id)["hasPendingUserInput"], false);
    advance(&host, 10 * 60_000).await;
    assert_eq!(details(&host.adapter, InterruptTurn), ["turn-wake"]);
    assert_eq!(cancel_rows().len(), 1);
    stream.finish().await;
}

// a quiet shell is live until its work ends, never swept by a turn

fn liveness(host: &TestHost, thread_id: &str) -> Value {
    summary(host, thread_id).get("backgroundLiveness").cloned().unwrap_or_default()
}
fn shell() -> Value {
    json!({ "payload": { "taskId": "sh-1", "taskType": "shell", "description": "npm run dev" } })
}

/// "a shell silent through a wake, through the user's own turn and for an hour still runs"
#[rt::test]
async fn a_silent_shell_still_runs() {
    let host = test_host();
    let id = thread(&host).await;
    let stream = Consumed::new(&host, &id);
    stream.emit("task.started", shell()).await;
    stream.handled_all().await;
    assert_eq!(liveness(&host, &id), "monitoring");

    // A wake: the provider starts a turn nobody sent; the server says nothing.
    host.clock.advance(60_000);
    stream.emit("turn.started", json!({ "turnId": "turn-wake" })).await;
    host.clock.advance(5_000);
    stream.emit("turn.completed", json!({ "turnId": "turn-wake", "payload": { "state": "completed" } })).await;
    stream.handled_all().await;
    assert_eq!(liveness(&host, &id), "monitoring", "a wake's end sweeps nothing");

    // The user's own turn, with the shell silent through it (a test suite, its output in a file).
    turn(&host, &id, "status?").await;
    let first = turn_id(&host.adapter, 0);
    stream.emit("turn.started", json!({ "turnId": first })).await;
    host.clock.advance(1_000);
    stream.emit("turn.completed", json!({ "turnId": first, "payload": { "state": "completed" } })).await;
    stream.handled_all().await;
    assert_eq!(liveness(&host, &id), "monitoring", "silence through a turn is not an end");
    host.clock.advance(60 * 60_000);
    assert_eq!(liveness(&host, &id), "monitoring", "nor an hour of it");
    assert_eq!(host.orchestrator.background_work_thread_ids(), [id.clone()], "a deploy's drain keeps waiting");

    // Its own end does end it.
    stream.emit("task.completed", json!({ "payload": { "taskId": "sh-1", "taskType": "shell", "status": "completed" } })).await;
    stream.handled_all().await;
    assert_eq!(liveness(&host, &id), Value::Null);
    stream.finish().await;
}

/// "an adapter that reports the shell's process gone ends it at once"
#[rt::test]
async fn an_adapter_that_reports_the_shell_gone_ends_it_at_once() {
    let host = test_host();
    let running = Rc::new(Cell::new(true));
    let live = running.clone();
    host.adapter.overrides.background_task_live.set(Rc::new(move |_, _| Some(live.get())));
    let id = thread(&host).await;
    let stream = Consumed::new(&host, &id);
    stream.emit("task.started", shell()).await;
    stream.handled_all().await;
    assert_eq!(liveness(&host, &id), "monitoring");
    running.set(false);
    assert_eq!(liveness(&host, &id), Value::Null);
    assert!(host.orchestrator.background_work_thread_ids().is_empty());
    stream.finish().await;
}

// interrupt

/// "ends the thread's session-tool calls before the adapter is interrupted"
#[rt::test]
async fn ends_the_session_tool_calls_before_the_interrupt() {
    let order: Rc<RefCell<Vec<String>>> = Rc::default();
    let told = order.clone();
    let on_turn_interrupt: Rc<dyn Fn(&str)> = Rc::new(move |thread_id| told.borrow_mut().push(format!("tools:{thread_id}")));
    let host = create_test_host(TestHostOptions { on_turn_interrupt: Some(on_turn_interrupt), ..Default::default() });
    let interrupted = order.clone();
    host.adapter.overrides.interrupt_turn.set(Rc::new(move |_, _| {
        interrupted.borrow_mut().push("interrupt".to_owned());
        Promise::resolved(Ok(()))
    }));
    let id = thread(&host).await;
    turn(&host, &id, "go").await;
    send(&host, &id, "interrupt", json!({ "turnId": turn_id(&host.adapter, 0) })).await;
    settle(&host).await;
    assert_eq!(*order.borrow(), [format!("tools:{id}"), "interrupt".to_owned()]);
    stop(&host).await;
}

/// "marks the timeline when the delegate stop cascade interrupts (a cause), and only then; a malformed cause is dropped"
#[rt::test]
async fn marks_the_timeline_when_a_stop_cascade_interrupts() {
    let host = test_host();
    let id = thread(&host).await;
    turn(&host, &id, "go").await;
    let cause = json!({ "kind": "parent-stopped", "parentSessionId": "parent-1", "parentTitle": "Plan the release", "action": "interrupted" });
    send(&host, &id, "interrupt", json!({ "turnId": turn_id(&host.adapter, 0), "cause": cause })).await;
    settle(&host).await;
    assert!(kinds(&host.adapter).contains(&InterruptTurn), "it still interrupts");
    let marks = rows(&host, &id, "session.stop-cascaded");
    assert_eq!(marks.len(), 1);
    assert_eq!(marks[0]["summary"], "Stopped because “Plan the release” was interrupted");
    assert_eq!(marks[0]["payload"], cause);
    send(&host, &id, "interrupt", json!({})).await;
    send(&host, &id, "interrupt", json!({ "cause": { "kind": "parent-stopped", "action": "nuked" } })).await;
    settle(&host).await;
    assert_eq!(rows(&host, &id, "session.stop-cascaded").len(), 1, "no cause, no mark");
    stop(&host).await;
}

/// "settles every pending request as cancel BEFORE interrupting"
#[rt::test]
async fn settles_every_pending_request_before_interrupting() {
    let host = test_host();
    let id = thread(&host).await;
    send(&host, &id, "turn", json!({ "input": "go" })).await;
    open_approval(&host, "req-1", &id).await;
    open_question(&host, "q-1", false, None, &id).await;
    settle(&host).await;
    send(&host, &id, "interrupt", json!({ "turnId": turn_id(&host.adapter, 0) })).await;
    settle(&host).await;

    let order = kinds(&host.adapter);
    let index = |kind| order.iter().position(|each| *each == kind).unwrap();
    assert!(index(RespondToApproval) < index(InterruptTurn), "approval cancelled before the interrupt");
    assert!(index(RespondToUserInput) < index(InterruptTurn), "question cancelled before the interrupt");
    assert_eq!(details(&host.adapter, RespondToApproval)[0], json!({ "requestId": "req-1", "decision": "cancel" }));
    // …and the resolutions are on the wire as resolved rows.
    assert_eq!(rows(&host, &id, "approval.resolved").len() + rows(&host, &id, "user-input.resolved").len(), 2);
    stop(&host).await;
}

/// A settled answer is written by the adapter's transport a moment after the call that settled it returned: the interrupt leaves it that moment, or
/// the CLI hears the cancel first and ends the question itself.
#[rt::test]
async fn a_cancelled_question_is_on_the_wire_before_the_interrupt() {
    let host = test_host();
    let id = thread(&host).await;
    let wire: Rc<RefCell<Vec<bool>>> = Rc::default();
    let (written, adapter) = (wire.clone(), Rc::downgrade(&host.adapter));
    host.adapter.overrides.respond_to_user_input.set(Rc::new(move |_, _| {
        let (written, adapter) = (written.clone(), adapter.clone());
        rt::spawn(async move {
            // The request's handler resumes, then the peer that awaits it writes.
            rt::promise::after_microtasks(2).await;
            written.borrow_mut().push(kinds(&adapter.upgrade().unwrap()).contains(&InterruptTurn));
        })
        .detach();
        Promise::resolved(Ok(()))
    }));
    send(&host, &id, "turn", json!({ "input": "go" })).await;
    open_question(&host, "q-1", false, None, &id).await;
    settle(&host).await;
    send(&host, &id, "interrupt", json!({ "turnId": turn_id(&host.adapter, 0) })).await;
    settle(&host).await;
    assert_eq!(*wire.borrow(), [false], "answered once, and not after the interrupt");
    assert!(kinds(&host.adapter).contains(&InterruptTurn));
    stop(&host).await;
}

/// "is valid with no running turn and stops background work"
#[rt::test]
async fn is_valid_with_no_running_turn() {
    let host = test_host();
    let id = thread(&host).await;
    turn(&host, &id, "go").await;
    end_turn(&host, &id).await;
    assert_eq!(summary(&host, &id)["latestTurn"]["state"], "completed");
    send(&host, &id, "interrupt", json!({})).await;
    settle(&host).await;
    assert_eq!(details(&host.adapter, InterruptTurn)[0], Value::Null, "no turnId is sent when the session is not running");
    stop(&host).await;
}

/// "drops a stale interrupt so it cannot kill the next turn"
#[rt::test]
async fn drops_a_stale_interrupt() {
    let host = test_host();
    let id = thread(&host).await;
    turn(&host, &id, "one").await;
    // The client is still looking at the previous turn.
    send(&host, &id, "interrupt", json!({ "turnId": "turn-0" })).await;
    settle(&host).await;
    assert_eq!(count_calls(&host.adapter, InterruptTurn), 0, "a Stop aimed at a settled turn is a no-op");
    // The current turn is still live and interruptible.
    send(&host, &id, "interrupt", json!({ "turnId": "turn-1" })).await;
    settle(&host).await;
    assert_eq!(count_calls(&host.adapter, InterruptTurn), 1);
    stop(&host).await;
}

/// "appends provider.turn.interrupt.failed when no session is bound"
#[rt::test]
async fn an_interrupt_with_no_session_appends_a_failure() {
    let host = test_host();
    let id = thread(&host).await;
    assert!(send(&host, &id, "interrupt", json!({})).await > 0, "the command still answers with a sequence");
    settle(&host).await;
    assert_eq!(rows(&host, &id, "provider.turn.interrupt.failed").len(), 1);
    stop(&host).await;
}

/// "writes no failure for Orquester's own interrupt when no session is bound"
///
/// The busy account switch's second interrupt lands after the first one ended the session: with nothing left to stop, it did its job and the timeline
/// shows no error.
#[rt::test]
async fn orquesters_own_interrupt_with_no_session_writes_no_failure() {
    let host = test_host();
    let id = thread(&host).await;
    send(&host, &id, "interrupt", json!({ "cascade": false })).await;
    settle(&host).await;
    assert!(rows(&host, &id, "provider.turn.interrupt.failed").is_empty());
    stop(&host).await;
}

// compaction

/// "refuses compaction while a turn is running"
#[rt::test]
async fn refuses_compaction_while_a_turn_runs() {
    let host = test_host();
    let id = thread(&host).await;
    turn(&host, &id, "first").await;
    assert_eq!(refused(command(&host, &id, "compact", json!({})).await, "COMPACTION_UNAVAILABLE").status(), 409);
    stop(&host).await;
}

/// The adapter's `compact` waits on the gate, then answers `then()`.
fn hold_compact(host: &TestHost, then: impl Fn(&str) -> Promise<Result<()>> + 'static) -> Rc<Deferred<()>> {
    let gate = Rc::new(Deferred::new());
    let (waited, then) = (gate.promise(), Rc::new(then));
    host.adapter.overrides.compact.set(Rc::new(move |thread_id: &str| {
        let (waited, then, thread_id) = (waited.clone(), then.clone(), thread_id.to_owned());
        rt::spawn(async move {
            waited.await;
            then(&thread_id).await
        })
    }));
    gate
}

/// "a /turn during compaction is queued and replayed in order, reusing its message id"
#[rt::test]
async fn a_turn_during_compaction_is_queued_and_replayed() {
    let host = test_host();
    let id = thread(&host).await;
    // Give the thread a conversation so compaction is allowed, and settle the turn.
    turn(&host, &id, "first").await;
    end_turn(&host, &id).await;
    // Hold the compaction open so the next /turn genuinely lands during it.
    let original = host.adapter.original();
    let gate = hold_compact(&host, move |thread_id| original.compact(thread_id));
    send(&host, &id, "compact", json!({})).await;
    // The compact effect is now parked inside the adapter call.
    immediate().await;
    send(&host, &id, "turn", json!({ "input": "queued" })).await;
    immediate().await;
    assert_eq!(sends(&host), 1, "the queued turn has not been sent yet");

    gate.resolve(());
    settle(&host).await;
    let turns = details(&host.adapter, SendTurn);
    assert_eq!(turns.len(), 2);
    assert_eq!(turns[1]["input"], "queued");
    // One user bubble per message, not two: first, /compact, queued.
    assert_eq!(messages(&host, &id).len(), 3);
    stop(&host).await;
}

/// "a failed compaction rejects queued messages without sending them"
#[rt::test]
async fn a_failed_compaction_rejects_queued_messages() {
    let host = test_host();
    let id = thread(&host).await;
    turn(&host, &id, "first").await;
    end_turn(&host, &id).await;
    let gate = hold_compact(&host, |_| Promise::resolved(Err(Error::new("compaction blew up"))));
    send(&host, &id, "compact", json!({})).await;
    immediate().await;
    send(&host, &id, "turn", json!({ "input": "queued" })).await;
    immediate().await;
    gate.resolve(());
    settle(&host).await;
    assert_eq!(rows(&host, &id, "provider.turn.start.failed").len(), 2, "both compaction and queued message have a visible failure");
    assert_eq!(last_turn(&host.adapter)["input"], "first", "the queued input was never sent");
    stop(&host).await;
}

/// The adapter's `compact` ends only when the provider is stopped (`override_stop`), as an error. Resolves the first once it was asked.
fn compact_until_stopped(host: &TestHost) -> (Promise<()>, Rc<Deferred<()>>) {
    let (asked, ended) = (Rc::new(Deferred::new()), Rc::new(Deferred::new()));
    let (reached, end) = (asked.clone(), ended.promise());
    host.adapter.overrides.compact.set(Rc::new(move |_: &str| {
        reached.resolve(());
        let end = end.clone();
        rt::spawn(async move {
            end.await;
            Err(Error::new("aborted"))
        })
    }));
    (asked.promise(), ended)
}

/// What a Stop during a compaction leaves: the message queued before it cancelled, the one sent after it sent.
async fn stop_during_a_compaction(host: &TestHost, id: &str, name: &str, asked: Promise<()>) {
    send(host, id, "compact", json!({})).await;
    asked.await;
    send(host, id, "turn", json!({ "input": "before the stop" })).await;
    send(host, id, name, json!({})).await;
    send(host, id, "turn", json!({ "input": "after the stop" })).await;
    settle(host).await;
    let details_of: Vec<Value> =
        rows(host, id, "provider.turn.start.failed").iter().map(|row| row["payload"]["detail"].clone()).collect();
    assert_eq!(details_of, ["Context compaction was interrupted. Send this message again to continue."]);
    let sent: Vec<Value> = details(&host.adapter, SendTurn).iter().map(|turn| turn["input"].clone()).collect();
    assert_eq!(sent, ["first", "after the stop"]);
}

/// "interrupt during a compaction reaches the provider at once and cancels the queued message"
#[rt::test]
async fn interrupt_during_a_compaction_reaches_the_provider_at_once() {
    let host = test_host();
    let id = thread(&host).await;
    turn(&host, &id, "first").await;
    end_turn(&host, &id).await;
    let (asked, ended) = compact_until_stopped(&host);
    let original = host.adapter.original();
    host.adapter.overrides.interrupt_turn.set(Rc::new(move |thread_id: &str, turn_id: Option<&str>| {
        ended.resolve(());
        original.interrupt_turn(thread_id, turn_id)
    }));
    stop_during_a_compaction(&host, &id, "interrupt", asked).await;
    stop(&host).await;
}

/// "session/stop during a compaction reaches the provider at once and cancels the queued message"
#[rt::test]
async fn session_stop_during_a_compaction_reaches_the_provider_at_once() {
    let host = test_host();
    let id = thread(&host).await;
    turn(&host, &id, "first").await;
    end_turn(&host, &id).await;
    let (asked, ended) = compact_until_stopped(&host);
    let original = host.adapter.original();
    host.adapter.overrides.stop_session.set(Rc::new(move |thread_id: &str, options| {
        ended.resolve(());
        original.stop_session(thread_id, options)
    }));
    stop_during_a_compaction(&host, &id, "session/stop", asked).await;
    stop(&host).await;
}

/// "a stop that comes before the compaction's turn has opened interrupts that turn"
#[rt::test]
async fn a_stop_before_the_compactions_turn_has_opened_interrupts_that_turn() {
    let host = test_host();
    let id = thread(&host).await;
    turn(&host, &id, "first").await;
    end_turn(&host, &id).await;
    let (asked, opened) = (Rc::new(Deferred::new()), Rc::new(Deferred::<()>::new()));
    let (reached, open, original) = (asked.clone(), opened.promise(), host.adapter.original());
    // Answers as its turn begins, the way a slash command does.
    host.adapter.overrides.compact.set(Rc::new(move |thread_id: &str| {
        reached.resolve(());
        let (open, original) = (open.clone(), original.clone());
        let compact = SendTurnInput {
            thread_id: thread_id.to_owned(),
            input: "/compact".to_owned(),
            attachments: vec![],
            model_selection: None,
            interaction_mode: InteractionMode::Default,
            continuation: None,
        };
        rt::spawn(async move {
            open.await;
            original.send_turn(compact).await.map(drop)
        })
    }));
    let original = host.adapter.original();
    host.adapter.overrides.interrupt_turn.set(Rc::new(move |thread_id: &str, turn_id: Option<&str>| {
        opened.resolve(());
        original.interrupt_turn(thread_id, turn_id)
    }));

    send(&host, &id, "compact", json!({})).await;
    asked.promise().await;
    send(&host, &id, "interrupt", json!({})).await;
    settle(&host).await;
    assert_eq!(details(&host.adapter, InterruptTurn), [Value::Null, json!("turn-2")]);
    stop(&host).await;
}

/// "a stop that comes before the provider was asked to compact leaves it unasked"
#[rt::test]
async fn a_stop_before_the_provider_was_asked_to_compact_leaves_it_unasked() {
    let host = test_host();
    let id = thread(&host).await;
    turn(&host, &id, "first").await;
    send(&host, &id, "session/stop", json!({})).await;
    settle(&host).await;
    let (started, release) = (Rc::new(Deferred::new()), Rc::new(Deferred::<()>::new()));
    let (starting, gate, original) = (started.clone(), release.promise(), host.adapter.original());
    host.adapter.overrides.start_session.set(Rc::new(move |input| {
        starting.resolve(());
        let (gate, original) = (gate.clone(), original.clone());
        rt::spawn(async move {
            gate.await;
            original.start_session(input).await
        })
    }));

    send(&host, &id, "compact", json!({})).await;
    started.promise().await;
    send(&host, &id, "interrupt", json!({})).await;
    release.resolve(());
    settle(&host).await;
    assert_eq!(count_calls(&host.adapter, Compact), 0);
    assert_eq!(count_calls(&host.adapter, InterruptTurn), 1);
    assert_eq!(snapshot(&host, &id).await["head"]["session"]["status"], "ready", "not left starting");
    stop(&host).await;
}

/// "a /turn that is exactly /compact takes the host-native path"
#[rt::test]
async fn a_turn_that_is_exactly_compact_takes_the_host_native_path() {
    let host = test_host();
    let id = thread(&host).await;
    turn(&host, &id, "hello").await;
    end_turn(&host, &id).await;
    turn(&host, &id, " /Compact ").await;
    assert_eq!(count_calls(&host.adapter, Compact), 1);
    // Persisted verbatim, never as a turn.
    assert_eq!(messages(&host, &id).last().unwrap()["payload"]["text"], "/Compact");
    assert_eq!(sends(&host), 1);
    stop(&host).await;
}

/// "refuses compaction on an empty conversation"
#[rt::test]
async fn refuses_compaction_on_an_empty_conversation() {
    let host = test_host();
    let id = thread(&host).await;
    refused(command(&host, &id, "compact", json!({})).await, "COMMAND_REJECTED");
    stop(&host).await;
}

// session restart policy

/// "a runtime-mode change at an idle point restarts the session carrying the cursor"
#[rt::test]
async fn a_runtime_mode_change_at_an_idle_point_restarts_the_session() {
    let host = test_host();
    let id = thread(&host).await;
    turn(&host, &id, "go").await;
    end_turn(&host, &id).await;
    settle(&host).await;
    send(&host, &id, "mode", json!({ "runtimeMode": "full-access" })).await;
    settle(&host).await;
    assert_eq!(starts(&host), 2);
    let start = last_start(&host.adapter);
    assert_eq!(start["runtimeMode"], "full-access");
    assert_eq!(start["resumeCursor"], json!({ "cursor": "turn-1" }));
    stop(&host).await;
}

/// "under a running turn, a model change waits for the idle point and a permission change is refused"
#[rt::test]
async fn under_a_running_turn_a_model_change_waits() {
    let host = test_host();
    let id = thread(&host).await;
    turn(&host, &id, "go").await;
    send(&host, &id, "mode", json!({ "modelSelection": { "model": "next-model" } })).await;
    settle(&host).await;
    refused(command(&host, &id, "mode", json!({ "runtimeMode": "full-access" })).await, "COMMAND_REJECTED");
    assert_eq!(starts(&host), 1, "the running turn lives on");

    end_turn(&host, &id).await;
    settle(&host).await;
    turn(&host, &id, "next").await;
    assert_eq!(starts(&host), 2, "the next idle send applies it");
    assert_eq!(last_start(&host.adapter)["modelSelection"]["model"], "next-model");
    stop(&host).await;
}

/// A host whose session-tool list is stale while the flag says so.
fn stale_tools_host() -> (TestHost, Rc<Cell<bool>>) {
    let stale = Rc::new(Cell::new(false));
    let read = stale.clone();
    let host = create_test_host(TestHostOptions { session_tools_stale: Some(Rc::new(move |_: &str| read.get())), ..Default::default() });
    (host, stale)
}
fn active_turn(host: &TestHost, thread_id: &str) -> Option<String> {
    host.orchestrator.thread_context(thread_id).and_then(|context| context.session.and_then(|session| session.active_turn_id.clone()))
}

/// "a session-tool list the session cannot take in-session never restarts it under a running turn (a steer)"
#[rt::test]
async fn a_stale_tool_list_never_restarts_under_a_running_turn() {
    let (host, stale) = stale_tools_host();
    let id = thread(&host).await;
    turn(&host, &id, "go").await;
    assert!(active_turn(&host, &id).is_some(), "the turn runs");
    // The daemon pushed a new tool list while the turn runs: a steer must not kill the turn.
    stale.set(true);
    turn(&host, &id, "steer").await;
    assert_eq!(starts(&host), 1, "a steer never restarts the session");
    stale.set(false);
    stop(&host).await;
}

/// "…and restarts it, carrying the cursor, at the next idle point (the next turn's send)"
#[rt::test]
async fn a_stale_tool_list_restarts_at_the_next_idle_point() {
    let (host, stale) = stale_tools_host();
    let id = thread(&host).await;
    turn(&host, &id, "go").await;
    end_turn(&host, &id).await;
    settle(&host).await;
    assert_eq!(active_turn(&host, &id), None, "idle");
    stale.set(true);
    turn(&host, &id, "continue").await;
    assert_eq!(starts(&host), 2);
    assert_eq!(last_start(&host.adapter)["resumeCursor"], json!({ "cursor": "turn-1" }));
    stale.set(false);
    stop(&host).await;
}

/// "an autocompact limit set on a live chat reaches it at its next idle send, cursor carried"
#[rt::test]
async fn an_autocompact_limit_reaches_a_live_chat_at_its_next_idle_send() {
    let limits: Rc<RefCell<IndexMap<String, i64>>> = Rc::default();
    let read = limits.clone();
    let host = create_test_host(TestHostOptions {
        auto_compact_limits: Some(Rc::new(move |_| {
            let limits = read.borrow().clone();
            Box::pin(async move { Ok(limits) })
        })),
        ..Default::default()
    });
    let id = thread(&host).await;
    turn(&host, &id, "go").await;
    let start = last_start(&host.adapter);
    assert_eq!(start.get("autoCompactLimits"), None);
    let model = text(&start["modelSelection"]["model"]).to_owned();

    limits.borrow_mut().insert(model.clone(), 800_000);
    turn(&host, &id, "steer").await;
    assert_eq!(starts(&host), 1, "a running turn is left alone");
    end_turn(&host, &id).await;
    settle(&host).await;
    turn(&host, &id, "next").await;
    assert_eq!(starts(&host), 2);
    let start = last_start(&host.adapter);
    assert_eq!(start["autoCompactLimits"], json!({ model: 800_000 }));
    assert!(start["resumeCursor"].is_object(), "the conversation goes on");
    stop(&host).await;
}

/// "…but not while the turn's background subagents still run: a restart would kill them"
#[rt::test]
async fn no_restart_while_background_subagents_run() {
    let (host, stale) = stale_tools_host();
    let id = thread(&host).await;
    turn(&host, &id, "go").await;
    let consumed = host.orchestrator.consume(host.adapter.clone());
    emit(&host, &id, "task.started", json!({ "payload": { "taskId": "t1", "taskType": "subagent" } }));
    immediate().await;
    end_turn(&host, &id).await;
    settle(&host).await;
    assert_eq!(active_turn(&host, &id), None, "the turn is over");
    assert_eq!(host.orchestrator.background_work_thread_ids(), [id.clone()], "its subagent still runs");

    stale.set(true);
    turn(&host, &id, "while they work").await;
    assert_eq!(starts(&host), 1, "the live session takes the message");

    emit(&host, &id, "task.completed", json!({ "payload": { "taskId": "t1", "taskType": "subagent", "status": "completed" } }));
    immediate().await;
    end_turn(&host, &id).await;
    settle(&host).await;
    turn(&host, &id, "now").await;
    assert_eq!(starts(&host), 2, "restarted once nothing runs");
    stale.set(false);
    finish(&host, consumed).await;
}

/// "a session that asks for a fresh process gets it at the next idle send, cursor carried — never under a steer"
#[rt::test]
async fn a_session_that_asks_for_a_fresh_process_gets_it_at_the_next_idle_send() {
    let wanted = Rc::new(Cell::new(false));
    let host = test_host();
    let read = wanted.clone();
    host.adapter.overrides.wants_session_restart.set(Rc::new(move |_| read.get()));
    let id = thread(&host).await;
    turn(&host, &id, "go").await;
    // E.g. a per-task Stop reached a Claude subagent while the turn runs: a steer must not kill the turn.
    wanted.set(true);
    turn(&host, &id, "steer").await;
    assert_eq!(starts(&host), 1, "a steer never restarts the session");

    end_turn(&host, &id).await;
    settle(&host).await;
    turn(&host, &id, "resume them").await;
    let order = kinds(&host.adapter);
    let last = |kind| order.iter().rposition(|each| *each == kind).unwrap();
    assert_eq!(starts(&host), 2, "restarted once idle");
    assert!(last(StartSession) < last(SendTurn), "before the turn is delivered");
    assert_eq!(last_start(&host.adapter)["resumeCursor"], json!({ "cursor": "turn-2" }), "the cursor the steer left");
    wanted.set(false);
    stop(&host).await;
}

/// "a mode change on a thread with no session starts nothing"
#[rt::test]
async fn a_mode_change_with_no_session_starts_nothing() {
    let host = test_host();
    let id = thread(&host).await;
    send(&host, &id, "mode", json!({ "runtimeMode": "auto" })).await;
    settle(&host).await;
    assert_eq!(starts(&host), 0);
    stop(&host).await;
}

/// "lazy recovery: a turn after the session died starts a fresh one from the cursor"
#[rt::test]
async fn a_turn_after_the_session_died_starts_a_fresh_one() {
    let host = test_host();
    let id = thread(&host).await;
    turn(&host, &id, "one").await;
    // The child dies: the adapter forgets the session.
    host.adapter.stop_session(&id, StopSessionOptions::default()).await.unwrap();
    turn(&host, &id, "two").await;
    assert_eq!(starts(&host), 2);
    assert_eq!(last_start(&host.adapter)["resumeCursor"], json!({ "cursor": "turn-1" }));
    stop(&host).await;
}

/// "refuses to start a CLI below the minimum version"
#[rt::test]
async fn refuses_to_start_a_cli_below_the_minimum_version() {
    let opencode = scripted(AgentAdapterId::Opencode);
    let host = create_test_host(with_adapter(&opencode));
    let snapshot = json!({
        "id": "opencode", "refIds": ["opencode"], "installed": true, "version": "1.14.0", "status": "ready",
        "auth": { "status": "authenticated" }, "checkedAt": host.clock.now_iso(), "models": [], "slashCommands": [], "skills": [],
        "capabilities": rt::json::to_value(&opencode.capabilities()),
    });
    host.snapshots.set(rt::json::from_value(snapshot).unwrap());
    let id = host.create_thread(TestThreadInput { ref_id: Some("opencode".to_owned()), ..Default::default() }).await.unwrap();
    turn(&host, &id, "go").await;
    assert_eq!(count_calls(&opencode, StartSession), 0);
    assert!(!rows(&host, &id, "provider.turn.start.failed").is_empty());
    stop(&host).await;
}

#[derive(Clone, Copy, Default)]
struct SeedTurn {
    /// Its completion checkpoint, at that count.
    checkpoint: Option<i64>,
    /// Left running.
    running: bool,
}
const SETTLED: SeedTurn = SeedTurn { checkpoint: None, running: false };
const RUNNING: SeedTurn = SeedTurn { checkpoint: None, running: true };
fn checkpointed(turn_count: i64) -> SeedTurn {
    SeedTurn { checkpoint: Some(turn_count), running: false }
}

/// One turn, seeded the way a real thread gets it: the user's message and the `/turn` command's pending row, the provider's id adopted by a
/// `running` session, the turn settled by `ready`; each through the sink, in that order.
async fn seed_turn(host: &TestHost, turn_id: &str, seed: SeedTurn) {
    let message_id = format!("user:{turn_id}");
    let step = async |step: &str, r#type: &str, payload: Value| ingest(host, "thread-1", &format!("{turn_id}:{step}"), r#type, payload).await;
    let message =
        json!({ "messageId": message_id, "role": "user", "text": format!("prompt for {turn_id}"), "streaming": false, "turnId": null });
    step("message", "thread.message-sent", message).await;
    let start = json!({ "turnId": null, "messageId": message_id, "interactionMode": "default" });
    step("start", "thread.turn-start-requested", start).await;
    step("running", "thread.session-set", json!({ "session": { "status": "running", "activeTurnId": turn_id } })).await;
    if !seed.running {
        step("ready", "thread.session-set", json!({ "session": { "status": "ready", "activeTurnId": null } })).await;
    }
    if let Some(count) = seed.checkpoint {
        let checkpoint = json!({
            "turnCount": count, "turnId": turn_id, "ref": format!("refs/orquester/checkpoints/x/turn/{count}"), "status": "ready", "files": [],
            "assistantMessageId": null, "completedAt": host.clock.now_iso(),
        });
        step("checkpoint", "thread.turn-diff-completed", checkpoint).await;
    }
}

fn rollbacks(host: &TestHost) -> Vec<Value> {
    details(&host.adapter, RollbackThread)
}
/// The `turnCount` of every `thread.reverted` in the log, in order.
fn reverted_targets(host: &TestHost) -> Vec<Value> {
    pluck(&events(host, "thread-1", "thread.reverted"), "/payload/turnCount")
}
/// The counts of the completion checkpoints the log recorded for one turn.
fn captured_counts(host: &TestHost, turn_id: &str) -> Vec<Value> {
    let captures = events(host, "thread-1", "thread.turn-diff-completed");
    captures.iter().filter(|event| event["payload"]["turnId"] == turn_id).map(|event| event["payload"]["turnCount"].clone()).collect()
}
async fn head_turn_count(host: &TestHost) -> Value {
    snapshot(host, "thread-1").await["head"]["turnCount"].clone()
}
fn pruned(host: &TestHost) -> Vec<(i64, Vec<i64>)> {
    let pruned = host.checkpoints.pruned.borrow();
    assert!(pruned.iter().all(|each| each.thread_id == "thread-1"));
    pruned.iter().map(|each| (each.target_turn_count, each.dropped_turn_counts.clone())).collect()
}
/// Every capture the host asked for: the turn and the ordinal it named.
fn turn_end_requests(host: &TestHost) -> Vec<(Option<String>, Option<i64>)> {
    let requests = host.checkpoints.turn_end_requests.borrow();
    assert!(requests.iter().all(|request| request.thread_id == "thread-1"));
    requests.iter().map(|request| (request.turn_id.clone(), request.turn_count)).collect()
}
async fn revert(host: &TestHost, thread_id: &str, target_turn_count: i64) {
    send(host, thread_id, "revert", json!({ "targetTurnCount": target_turn_count })).await;
    settle(host).await;
}

/// Yield until `done()` holds: `consume` runs on the adapter's stream, so there is no receipt to wait on. Bounded, and never a timed sleep.
async fn until(done: impl Fn() -> bool) {
    for _ in 0..100 {
        if done() {
            break;
        }
        immediate().await;
    }
    assert!(done(), "the runtime event was never consumed");
}
fn turn_boundary(host: &TestHost, r#type: &str, turn_id: &str) {
    let payload = if r#type == "turn.completed" { json!({ "state": "completed" }) } else { json!({}) };
    emit(host, "thread-1", r#type, json!({ "turnId": turn_id, "payload": payload }));
}

// revert

/// "resumes a stopped conversation from its binding before the first rewind after a restart"
#[rt::test]
async fn resumes_a_stopped_conversation_before_the_first_rewind() {
    let first = create_test_host(with_adapter(&scripted(AgentAdapterId::Codex)));
    let id = thread(&first).await;
    turn(&first, &id, "one").await;
    send(&first, &id, "session/stop", json!({})).await;
    settle(&first).await;
    stop(&first).await;

    let codex = scripted(AgentAdapterId::Codex);
    let host = create_test_host(TestHostOptions { store: Some(first.store.clone()), ..with_adapter(&codex) });
    let original = codex.original();
    codex.overrides.rollback_thread.set(Rc::new(move |thread_id, turns, target| {
        if !original.has_session(thread_id) {
            return Promise::resolved(Err(Error::new("no live session")));
        }
        original.rollback_thread(thread_id, turns, target)
    }));
    revert(&host, &id, 0).await;
    assert_eq!(reverted_targets(&host), [0]);
    let start = last_start(&codex);
    assert_eq!(start["resumeCursor"], json!({ "cursor": "turn-1" }));
    assert_eq!(start["requireResume"], true);
    assert!(codex.last_turn().is_none(), "a rewind never sends a prompt");
    stop(&host).await;
}

fn resumed_thread() -> TestThreadInput {
    let resume = rt::json::from_value(json!({ "home": "account", "conversationId": "source" })).unwrap();
    TestThreadInput { resume: Some(resume), ..Default::default() }
}

/// "keeps the fork's cursor when the session exits and the host restarts after rewinding"
#[rt::test]
async fn keeps_the_forks_cursor_across_an_exit_and_a_restart() {
    let host = test_host();
    let orchestrator = Rc::downgrade(&host.orchestrator);
    let context = Rc::new(move |thread_id: &str| Ok(orchestrator.upgrade().and_then(|orchestrator| orchestrator.thread_context(thread_id))));
    use_ingestion(&host, IngestionOptions {
        thread_context: Some(context),
        ..ingestion_options(&host)
    });
    let id = host.create_thread(resumed_thread()).await.unwrap();
    settle(&host).await;
    let overrides = || RuntimeEventOverrides { thread_id: Some(id.clone()), ..Default::default() };
    let started = runtime_event_json("session.started", json!({ "resume": { "threadId": id, "resume": "source" } }), overrides());
    host.ingestion.ingest(started).await.unwrap();
    settle(&host).await;
    seed_turn(&host, "p-1", SETTLED).await;
    seed_turn(&host, "p-2", SETTLED).await;
    let cursor = json!({ "threadId": id, "resume": "fork" });
    let (original, fork) = (host.adapter.original(), cursor.clone());
    host.adapter.overrides.rollback_thread.set(Rc::new(move |_, _, _| {
        let mut session = original.list_sessions().remove(0);
        session.resume_cursor = Some(fork.clone());
        Promise::resolved(Ok(Some(session)))
    }));
    revert(&host, &id, 1).await;
    assert_eq!(reverted_targets(&host), [1]);
    let exited = runtime_event_json("session.exited", json!({ "exitKind": "graceful", "recoverable": true }), overrides());
    host.ingestion.ingest(exited).await.unwrap();
    settle(&host).await;
    assert_eq!(snapshot(&host, &id).await["head"]["session"]["resumeCursor"], cursor);
    stop(&host).await;

    let next = create_test_host(TestHostOptions { store: Some(host.store.clone()), ..Default::default() });
    turn(&next, &id, "continue").await;
    assert_eq!(last_start(&next.adapter)["resumeCursor"], cursor);
    stop(&next).await;
}

/// "can resume a stopped chat directly at the cut without opening the old conversation"
#[rt::test]
async fn can_resume_a_stopped_chat_directly_at_the_cut() {
    let host = test_host();
    let id = host.create_thread(resumed_thread()).await.unwrap();
    settle(&host).await;
    seed_turn(&host, "p-1", SETTLED).await;
    seed_turn(&host, "p-2", SETTLED).await;
    send(&host, &id, "session/stop", json!({})).await;
    settle(&host).await;
    let before = kinds(&host.adapter).len();
    let cursor = json!({ "threadId": id, "resume": "cut" });
    let (original, cut) = (host.adapter.original(), cursor.clone());
    host.adapter.overrides.start_rewound_session.set(Rc::new(move |mut input, target| {
        assert_eq!(target.first_removed_turn_id, "p-2");
        assert_eq!(input.resume_cursor.as_ref().unwrap()["resume"], "source");
        input.resume_cursor = Some(cut.clone());
        original.start_session(input)
    }));
    revert(&host, &id, 1).await;
    assert_eq!(reverted_targets(&host), [1]);
    assert_eq!(last_start(&host.adapter)["resumeCursor"], cursor);
    let operations = kinds(&host.adapter).split_off(before);
    assert_eq!(operations.iter().filter(|kind| **kind == StartSession).count(), 1);
    assert!(!operations.contains(&RollbackThread));
    stop(&host).await;
}

/// "refuses a revert target above the started turns even when checkpoint counts are higher"
#[rt::test]
async fn refuses_a_revert_target_above_the_started_turns() {
    let host = test_host();
    let id = thread(&host).await;
    seed_turn(&host, "p-1", SETTLED).await;
    // A checkpoint numbered far above the turn count must not widen what a rewind may target: the checkpoint list is no longer the counter.
    seed_turn(&host, "p-2", checkpointed(5)).await;
    refused(command(&host, &id, "revert", json!({ "targetTurnCount": 3 })).await, "COMMAND_REJECTED");
    settle(&host).await;
    assert!(rollbacks(&host).is_empty());
    assert!(pruned(&host).is_empty());
    assert!(reverted_targets(&host).is_empty());
    stop(&host).await;
}

/// "refuses while a turn is running"
#[rt::test]
async fn refuses_a_revert_while_a_turn_runs() {
    let host = test_host();
    let id = thread(&host).await;
    seed_turn(&host, "p-1", SETTLED).await;
    seed_turn(&host, "p-2", RUNNING).await;
    refused(command(&host, &id, "revert", json!({ "targetTurnCount": 1 })).await, "COMMAND_REJECTED");
    settle(&host).await;
    assert!(rollbacks(&host).is_empty());
    stop(&host).await;
}

/// "checks rollback support before touching disk, and lands the failure as a row"
#[rt::test]
async fn checks_rollback_support_before_touching_disk() {
    let grok = scripted(AgentAdapterId::Grok);
    let host = create_test_host(with_adapter(&grok));
    let id = host.create_thread(TestThreadInput { ref_id: Some("grok".to_owned()), ..Default::default() }).await.unwrap();
    seed_turn(&host, "p-1", checkpointed(1)).await;
    revert(&host, &id, 0).await;
    assert_eq!(count_calls(&grok, RollbackThread), 0);
    assert!(pruned(&host).is_empty(), "nothing on disk was touched");
    let failures = rows(&host, &id, "checkpoint.revert.failed");
    assert_eq!(failures[0]["tone"], "error");
    assert!(reverted_targets(&host).is_empty(), "a refused rewind records no revert");
    stop(&host).await;
}

/// "rewinds a thread with ZERO checkpoints, naming the cut to the adapter by turn id"
#[rt::test]
async fn rewinds_a_thread_with_zero_checkpoints() {
    let host = test_host();
    let id = thread(&host).await;
    // A non-git project: three turns, not one checkpoint.
    for turn_id in ["p-1", "p-2", "p-3"] {
        seed_turn(&host, turn_id, SETTLED).await;
    }
    revert(&host, &id, 1).await;
    let target = json!({ "firstRemovedTurnId": "p-2", "droppedTurnIds": ["p-2", "p-3"], "retainedTurnIds": ["p-1"] });
    assert_eq!(rollbacks(&host), [json!({ "numTurns": 2, "target": target })]);
    assert_eq!(pruned(&host), [(1, vec![])]);
    assert_eq!(reverted_targets(&host), [1]);
    assert!(rows(&host, &id, "checkpoint.revert.failed").is_empty());
    stop(&host).await;
}

/// "prunes the dropped turns' own checkpoints, even where their counts are dense"
#[rt::test]
async fn prunes_the_dropped_turns_own_checkpoints() {
    let host = test_host();
    let id = thread(&host).await;
    // A resumed thread checkpointed before the counts followed the turns: only its 3rd and 4th turns were captured, as turn/1 and turn/2. The old
    // counter called this thread two turns long and refused this very rewind.
    seed_turn(&host, "p-1", SETTLED).await;
    seed_turn(&host, "p-2", SETTLED).await;
    seed_turn(&host, "p-3", checkpointed(1)).await;
    seed_turn(&host, "p-4", checkpointed(2)).await;
    revert(&host, &id, 3).await;
    let target = json!({ "firstRemovedTurnId": "p-4", "droppedTurnIds": ["p-4"], "retainedTurnIds": ["p-1", "p-2", "p-3"] });
    assert_eq!(rollbacks(&host), [json!({ "numTurns": 1, "target": target })]);
    // `> 3` alone would leave the dropped turn's own turn/2 behind.
    assert_eq!(pruned(&host), [(3, vec![2])]);
    assert_eq!(reverted_targets(&host), [3]);
    stop(&host).await;
}

/// "a rewind whose refs cannot be deleted still cuts the timeline, and says so"
#[rt::test]
async fn a_rewind_whose_refs_cannot_be_deleted_still_cuts_the_timeline() {
    let host = test_host();
    let id = thread(&host).await;
    seed_turn(&host, "p-1", checkpointed(1)).await;
    seed_turn(&host, "p-2", checkpointed(2)).await;
    host.checkpoints.prune_above.set(Rc::new(|_| Promise::resolved(Err(Error::new("the box cannot be reached")))));

    revert(&host, &id, 1).await;

    assert_eq!(rollbacks(&host).len(), 1);
    assert_eq!(reverted_targets(&host), [1]);
    let rows = activities(&host, &id);
    assert_eq!(pluck(&rows, "/activityKind"), ["runtime.warning"]);
    assert_eq!(pluck(&rows, "/payload/detail"), ["the box cannot be reached"]);
    stop(&host).await;
}

/// "a target equal to the started turns rolls nothing back and still records the revert"
#[rt::test]
async fn a_target_equal_to_the_started_turns_rolls_nothing_back() {
    let host = test_host();
    let id = thread(&host).await;
    seed_turn(&host, "p-1", checkpointed(1)).await;
    seed_turn(&host, "p-2", checkpointed(2)).await;
    revert(&host, &id, 2).await;
    assert!(rollbacks(&host).is_empty(), "nothing to cut, so the provider is not asked");
    assert_eq!(pruned(&host), [(2, vec![])]);
    assert_eq!(reverted_targets(&host), [2]);
    stop(&host).await;
}

/// "a new turn after a revert captures at target + 1 and moves head.turnCount there"
#[rt::test]
async fn a_new_turn_after_a_revert_captures_at_target_plus_one() {
    let host = test_host();
    let id = thread(&host).await;
    // Every seeded turn owns its checkpoint, so the kept rows survive the revert in the fold however it truncates.
    for (turn_id, n) in [("p-1", 1), ("p-2", 2), ("p-3", 3)] {
        seed_turn(&host, turn_id, checkpointed(n)).await;
    }
    revert(&host, &id, 2).await;
    assert_eq!(head_turn_count(&host).await, 2);

    // The next genuine turn: dispatched by the host, started and completed by the provider.
    turn(&host, &id, "again").await;
    let turn_id = turn_id(&host.adapter, 0);
    let consumed = host.orchestrator.consume(host.adapter.clone());
    turn_boundary(&host, "turn.started", &turn_id);
    turn_boundary(&host, "turn.completed", &turn_id);
    until(|| !turn_end_requests(&host).is_empty()).await;
    settle(&host).await;
    assert_eq!(turn_end_requests(&host), [(Some(turn_id.clone()), Some(3))]);
    assert_eq!(captured_counts(&host, &turn_id), [3], "a genuinely new turn is not dropped as a reverted one");
    assert_eq!(head_turn_count(&host).await, 3);
    finish(&host, consumed).await;
}

/// "a restart re-derives the guard from the log: a turn started after the revert lifts it"
#[rt::test]
async fn a_restart_rederives_the_revert_guard() {
    let host = test_host();
    let id = thread(&host).await;
    for (turn_id, n) in [("p-1", 1), ("p-2", 2), ("p-3", 3)] {
        seed_turn(&host, turn_id, checkpointed(n)).await;
    }
    revert(&host, &id, 2).await;
    // A new turn starts after the revert, and the host goes down under it.
    seed_turn(&host, "p-4", RUNNING).await;
    stop(&host).await;

    let next = create_test_host(TestHostOptions { store: Some(host.store.clone()), ..Default::default() });
    read(&next, &id, None).await;
    let consumed = next.orchestrator.consume(next.adapter.clone());
    turn_boundary(&next, "turn.completed", "p-4");
    until(|| !turn_end_requests(&next).is_empty()).await;
    settle(&next).await;
    assert_eq!(turn_end_requests(&next), [(Some("p-4".to_owned()), Some(3))]);
    assert_eq!(captured_counts(&next, "p-4"), [3]);
    assert_eq!(head_turn_count(&next).await, 3);
    finish(&next, consumed).await;
}

// error state and session stop

async fn error_session(host: &TestHost, thread_id: &str) {
    let session = json!({ "session": { "status": "error", "activeTurnId": null, "lastError": "boom" } });
    ingest(host, thread_id, "err", "thread.session-set", session).await;
}

/// "refuses interrupt in an error session while accepting session stop"
#[rt::test]
async fn refuses_interrupt_in_an_error_session() {
    let host = test_host();
    let id = thread(&host).await;
    error_session(&host, &id).await;
    refused(command(&host, &id, "interrupt", json!({})).await, "COMMAND_REJECTED");
    assert!(send(&host, &id, "session/stop", json!({})).await > 0);
    settle(&host).await;
    stop(&host).await;
}

/// "a message sent into an errored session restarts it and is sent"
///
/// A host restart that could not continue a turn settles the session as `error` and says "Send a new message to continue": the message must do exactly
/// that, with no stop first.
#[rt::test]
async fn a_message_into_an_errored_session_restarts_it() {
    let host = test_host();
    let id = thread(&host).await;
    error_session(&host, &id).await;
    assert!(turn(&host, &id, "continue").await > 0);
    let calls = kinds_for(&host.adapter, &id);
    assert!(calls.contains(&StartSession), "the session is started again");
    assert_eq!(calls.iter().filter(|kind| **kind == SendTurn).count(), 1);
    assert!(!calls.contains(&PrepareUserEnd), "a restart is not the user's end");
    assert_ne!(snapshot(&host, &id).await["head"]["session"]["status"], "error");
    stop(&host).await;
}

/// "a message sent into an errored but still live session stops it before starting again"
#[rt::test]
async fn a_message_into_an_errored_live_session_stops_it_first() {
    let host = test_host();
    let id = thread(&host).await;
    turn(&host, &id, "go").await;
    assert!(host.adapter.has_session(&id));
    error_session(&host, &id).await;
    turn(&host, &id, "continue").await;
    let mut calls = kinds_for(&host.adapter, &id);
    let mut restart = calls.split_off(calls.iter().position(|kind| *kind == SendTurn).unwrap() + 1);
    restart.retain(|kind| matches!(kind, StopSession | StartSession | SendTurn | SweepEndedSession));
    assert_eq!(restart, [StopSession, StartSession, SendTurn]);
    stop(&host).await;
}

/// "the user's end lets the adapter prepare it before any card is answered"
///
/// A card's cancel can end the provider (a Grok CLI that exits on it): what the adapter must read off its live provider, and the mark that the end is
/// the user's, comes FIRST.
#[rt::test]
async fn the_users_end_is_prepared_before_any_card_is_answered() {
    let host = test_host();
    let id = thread(&host).await;
    send(&host, &id, "turn", json!({ "input": "go" })).await;
    open_approval(&host, "req-1", &id).await;
    open_question(&host, "q-1", false, None, &id).await;
    settle(&host).await;
    send(&host, &id, "session/stop", json!({})).await;
    settle(&host).await;
    let mut order = kinds_for(&host.adapter, &id);
    let ends = [PrepareUserEnd, RespondToApproval, RespondToUserInput, StopSession, SweepEndedSession];
    order.retain(|kind| ends.contains(kind));
    assert_eq!(order, ends);
    stop(&host).await;
}

/// "the session stop command and a closed tab end the session for the user; a restart does not"
#[rt::test]
async fn a_stop_and_a_closed_tab_end_the_session_for_the_user() {
    let host = test_host();
    let stopped = thread_named(&host, "thread-stopped").await;
    turn(&host, &stopped, "go").await;
    send(&host, &stopped, "session/stop", json!({})).await;
    settle(&host).await;

    let restarted = thread_named(&host, "thread-restarted").await;
    turn(&host, &restarted, "go").await;
    end_turn(&host, &restarted).await;
    settle(&host).await;
    // A permission-mode change at an idle point restarts the session: the thread goes on, and so must what its agent left running.
    send(&host, &restarted, "mode", json!({ "runtimeMode": "full-access" })).await;
    settle(&host).await;

    let closed = thread_named(&host, "thread-closed").await;
    turn(&host, &closed, "go").await;
    host.orchestrator.delete_thread(&closed).await.unwrap();

    let stops = |thread_id: &str| -> Vec<Value> {
        let calls = host.adapter.calls.borrow();
        let of = calls.iter().filter(|call| call.kind == StopSession && call.thread_id.as_deref() == Some(thread_id));
        of.map(|call| call.detail.clone().unwrap_or_default()).collect()
    };
    assert_eq!(stops(&stopped), [json!({ "endedByUser": true })]);
    assert_eq!(stops(&closed), [json!({ "endedByUser": true })]);
    assert_eq!(stops(&restarted), [Value::Null], "a restart is not the user ending the session");
    let calls = |thread_id: &str, kind| kinds_for(&host.adapter, thread_id).into_iter().filter(|each| *each == kind).count();
    assert_eq!(calls(&stopped, SweepEndedSession), 1, "the user's end sweeps what earlier launches left running");
    assert_eq!(calls(&closed, SweepEndedSession), 1);
    assert_eq!(calls(&restarted, SweepEndedSession), 0, "a restart sweeps none of it");
    assert_eq!(calls(&stopped, PrepareUserEnd), 1, "the user's end is prepared for");
    assert_eq!(calls(&closed, PrepareUserEnd), 1);
    assert_eq!(calls(&restarted, PrepareUserEnd), 0, "a restart is no user's end");
    stop(&host).await;
}

/// "closing a tab whose session is no longer live still sweeps what its earlier launches left running"
///
/// A deploy, a restart or a crash ended the last launch without the user: its work runs on, and no session is live when the tab is closed.
#[rt::test]
async fn closing_a_cold_tab_still_sweeps() {
    let host = test_host();
    let id = thread_named(&host, "thread-cold").await;
    assert!(!host.adapter.has_session(&id));
    host.orchestrator.delete_thread(&id).await.unwrap();
    let mut calls = kinds_for(&host.adapter, &id);
    calls.retain(|kind| matches!(kind, StopSession | SweepEndedSession));
    assert_eq!(calls, [SweepEndedSession], "no session to stop; the sweep all the same");
    stop(&host).await;
}

/// "a deleted thread's checkpoint refs go after its running capture, with its launch config still there"
#[rt::test]
async fn a_deleted_threads_refs_go_after_its_running_capture() {
    let host = test_host();
    let input = TestThreadInput { cwd: Some("/work/project".to_owned()), ..Default::default() };
    let id = host.create_thread(input).await.unwrap();
    turn(&host, &id, "go").await;
    let turn_id = turn_id(&host.adapter, 0);

    let steps: Rc<RefCell<Vec<&str>>> = Rc::default();
    let held = Deferred::new();
    let (seen, release) = (steps.clone(), held.clone());
    host.checkpoints.turn_end_gate.set(Rc::new(move || {
        let (seen, held) = (seen.clone(), held.clone());
        rt::spawn(async move {
            held.promise().await;
            seen.borrow_mut().push("captured");
        })
    }));
    let (seen, orchestrator) = (steps.clone(), host.orchestrator.clone());
    host.checkpoints.delete_thread_refs.set(Rc::new(move |input| {
        let known = orchestrator.launch_config_for_cwd(&input.cwd).is_some();
        seen.borrow_mut().push(if known { "refs" } else { "refs of an unknown project" });
        Promise::resolved(Ok(()))
    }));
    let consumed = host.orchestrator.consume(host.adapter.clone());
    turn_boundary(&host, "turn.completed", &turn_id);
    until(|| !turn_end_requests(&host).is_empty()).await;

    let deleted = host.orchestrator.delete_thread(&id);
    until(|| log(&host, &id).iter().any(|event| event["type"] == "thread.deleted")).await;
    immediate().await;
    release.resolve(());
    deleted.await.unwrap();
    assert_eq!(*steps.borrow(), ["captured", "refs"]);
    finish(&host, consumed).await;
}

/// "thread.deleted is a log's last word: a row that comes while the thread is deleted is dropped"
#[rt::test]
async fn a_row_while_its_thread_is_deleted_is_dropped() {
    let host = test_host();
    let id = thread(&host).await;
    let seen: Rc<RefCell<Vec<Value>>> = Rc::default();
    let (deleting, late, into) = (host.clone(), id.clone(), seen.clone());
    host.checkpoints.delete_thread_refs.set(Rc::new(move |_| {
        let (host, id, seen) = (deleting.clone(), late.clone(), into.clone());
        rt::spawn(async move {
            adapter_resolution(&host, "late", Card::Approval, json!({}), &id).await;
            seen.borrow_mut().push(log(&host, &id).last().unwrap()["type"].clone());
            Ok(())
        })
    }));
    host.orchestrator.delete_thread(&id).await.unwrap();
    assert_eq!(*seen.borrow(), ["thread.deleted"]);
    stop(&host).await;
}

/// "a deleted chat's late rows are dropped, never a new log"
#[rt::test]
async fn a_deleted_chats_late_rows_are_dropped() {
    let host = test_host();
    let id = thread(&host).await;
    host.orchestrator.delete_thread(&id).await.unwrap();
    adapter_resolution(&host, "late", Card::Approval, json!({}), &id).await;
    assert!(host.store.list_threads().await.unwrap().is_empty());
    stop(&host).await;
}

/// "session/stop cancels a pending question with the host's cancel, never an empty answer"
#[rt::test]
async fn session_stop_cancels_a_pending_question() {
    let host = test_host();
    let id = thread(&host).await;
    send(&host, &id, "turn", json!({ "input": "go" })).await;
    open_question(&host, "q-9", false, None, &id).await;
    settle(&host).await;
    send(&host, &id, "session/stop", json!({})).await;
    settle(&host).await;
    assert_eq!(details(&host.adapter, RespondToUserInput), [json!({ "requestId": "q-9", "answers": {}, "cancel": true })]);
    let order = kinds(&host.adapter);
    let answered = order.iter().position(|kind| *kind == RespondToUserInput).unwrap();
    assert!(answered < order.iter().rposition(|kind| *kind == StopSession).unwrap());
    stop(&host).await;
}

// readiness gate

fn gated_host() -> TestHost {
    create_test_host(TestHostOptions { open_gate: Some(false), ..Default::default() })
}

/// "queues commands until the gate opens and runs them in arrival order"
#[rt::test]
async fn queues_commands_until_the_gate_opens() {
    let host = gated_host();
    let order: Rc<RefCell<Vec<&str>>> = Rc::default();
    let request = json!({
        "threadId": "thread-1", "projectPath": "/work/p", "cwd": "/work/p", "title": "t", "refId": "claude", "accountId": "acc1",
        "home": "account", "modelSelection": { "model": "m" }, "runtimeMode": "approval-required",
    });
    let created = host.orchestrator.create_thread(rt::json::from_value(request).unwrap());
    let into = order.clone();
    let first = rt::spawn(async move {
        created.await.unwrap();
        into.borrow_mut().push("create");
    });
    let answered = host.orchestrator.read_thread("thread-1", None, Default::default());
    let into = order.clone();
    let second = rt::spawn(async move {
        answered.await.unwrap();
        into.borrow_mut().push("read");
    });
    immediate().await;
    assert!(order.borrow().is_empty(), "nothing runs before the gate opens");
    host.orchestrator.open_gate();
    first.await;
    second.await;
    assert_eq!(*order.borrow(), ["create", "read"]);
    stop(&host).await;
}

/// "a failed gate fails every queued and subsequent command"
#[rt::test]
async fn a_failed_gate_fails_every_command() {
    let host = gated_host();
    let queued = command(&host, "thread-1", "turn", json!({ "input": "hi" }));
    host.orchestrator.fail_gate(Error::new("startup failed"));
    assert!(queued.await.unwrap_err().to_string().contains("startup failed"));
    let later = command(&host, "thread-1", "turn", json!({ "input": "hi" })).await;
    assert!(later.unwrap_err().to_string().contains("startup failed"));
    stop(&host).await;
}

// reads

/// "forces a snapshot when the range contains the thread's creation"
#[rt::test]
async fn forces_a_snapshot_when_the_range_contains_the_creation() {
    let host = test_host();
    let id = thread(&host).await;
    assert_eq!(read(&host, &id, Some(0)).await["kind"], "snapshot");
    stop(&host).await;
}

/// "forces a snapshot past the replay row budget"
#[rt::test]
async fn forces_a_snapshot_past_the_replay_row_budget() {
    let host = test_host();
    let id = thread(&host).await;
    // Grow the log past the 1 000-row replay budget.
    bulk_activities(&host, None, 1_001, &id, 0).await;
    assert_eq!(read(&host, &id, Some(1)).await["kind"], "snapshot");
    stop(&host).await;
}

/// "forces a snapshot when `after` is above the head"
#[rt::test]
async fn forces_a_snapshot_when_after_is_above_the_head() {
    let host = test_host();
    let id = thread(&host).await;
    assert_eq!(read(&host, &id, Some(9_999)).await["kind"], "snapshot");
    stop(&host).await;
}

/// "forces a snapshot when the log was truncated at a malformed line"
#[rt::test]
async fn forces_a_snapshot_when_the_log_was_truncated() {
    let host = test_host();
    let id = thread(&host).await;
    turn(&host, &id, "hello").await;
    host.store.truncate_at(&id, 2);
    assert_eq!(read(&host, &id, Some(1)).await["kind"], "snapshot");
    stop(&host).await;
}

// queue while the session is down

/// "persists the user message before any provider work, even when the start fails"
#[rt::test]
async fn persists_the_user_message_before_any_provider_work() {
    let host = test_host();
    let id = thread(&host).await;
    host.adapter.fail_next(ScriptedFailure::StartSession, Error::new("binary not found"));
    assert!(turn(&host, &id, "still mine").await > 0, "the command is accepted, not refused");
    assert_eq!(pluck(&messages(&host, &id), "/payload/text"), ["still mine"]);
    // The message survives; the failure is a timeline row, not a lost turn.
    assert!(!rows(&host, &id, "provider.turn.start.failed").is_empty());

    // A retry starts the session again.
    turn(&host, &id, "again").await;
    assert_eq!(sends(&host), 1);
    stop(&host).await;
}

// moving a running command to the background (Ctrl+B)

fn claude_that(capabilities: AdapterCapabilities) -> TestHost {
    let options = ScriptedAdapterOptions { id: Some(AgentAdapterId::Claude), capabilities: Some(capabilities), ..Default::default() };
    create_test_host(with_adapter(&create_scripted_adapter(options)))
}
fn backgrounds() -> AdapterCapabilities {
    AdapterCapabilities { supports_background_tasks: Some(true), ..scripted_adapter::default_scripted_capabilities() }
}

/// "hands the tool-use id to a capable adapter and records the request as an activity"
#[rt::test]
async fn hands_the_tool_use_id_to_a_capable_adapter() {
    let host = claude_that(backgrounds());
    let id = thread(&host).await;
    turn(&host, &id, "run it").await;
    assert!(send(&host, &id, "background", json!({ "toolUseId": "toolu_01" })).await > 0);
    settle(&host).await;
    assert_eq!(details(&host.adapter, BackgroundTasks)[0], json!({ "toolUseId": "toolu_01" }));
    assert!(!rows(&host, &id, "background.requested").is_empty(), "the user's request is a timeline activity");
    assert!(rows(&host, &id, "provider.background.failed").is_empty());
    stop(&host).await;
}

/// "is refused where the provider cannot do it, and when nothing is running"
#[rt::test]
async fn background_is_refused_where_it_cannot_be_done() {
    let host = test_host();
    let id = thread(&host).await;
    turn(&host, &id, "run it").await;
    refused(command(&host, &id, "background", json!({})).await, "COMMAND_REJECTED");

    let idle = claude_that(backgrounds());
    let idle_thread = thread(&idle).await;
    refused(command(&idle, &idle_thread, "background", json!({})).await, "COMMAND_REJECTED");
    stop(&host).await;
    stop(&idle).await;
}

// stopping one background task (/task/stop)

const WF: &str = "wvg2ao9ra";

/// A thread with a live session running a Claude workflow run.
async fn with_workflow(supports_task_stop: Option<bool>) -> (TestHost, String) {
    let host = claude_that(AdapterCapabilities { supports_task_stop, ..scripted_adapter::default_scripted_capabilities() });
    let id = thread(&host).await;
    turn(&host, &id, "run the audit").await;
    let task_row = async |kind: &str, payload: Value| {
        let row_id = format!("task-row-{}", next());
        push_activity(&host, &id, activity(&host, &row_id, "info", kind, kind, json!({ "payload": payload }))).await;
    };
    let run =
        json!({ "taskId": WF, "taskType": "local_workflow", "agentKind": "background", "workflowName": "audit", "description": "Audit" });
    task_row("task.started", run).await;
    let member = json!({
        "taskId": format!("{WF}:wf:1"), "taskType": "workflow_agent", "parentAgentId": WF, "agentKind": "agent", "status": "running",
    });
    task_row("task.progress", member).await;
    (host, id)
}

/// "hands a live workflow run's id to the adapter and records the request"
#[rt::test]
async fn hands_a_live_workflow_runs_id_to_the_adapter() {
    let (host, id) = with_workflow(Some(true)).await;
    send(&host, &id, "task/stop", json!({ "taskId": WF })).await;
    settle(&host).await;
    assert_eq!(details(&host.adapter, StopTask), [json!({ "taskId": WF })]);
    assert_eq!(rows(&host, &id, "task-stop.requested")[0]["payload"], json!({ "targetTaskId": WF }));
    stop(&host).await;
}

/// "refuses a workflow member or malformed stop before contacting the provider"
#[rt::test]
async fn refuses_a_workflow_member_or_malformed_stop() {
    let (host, id) = with_workflow(Some(true)).await;
    refused(command(&host, &id, "task/stop", json!({ "taskId": format!("{WF}:wf:1") })).await, "COMMAND_REJECTED");
    refused(command(&host, &id, "task/stop", json!({})).await, "INVALID_COMMAND");
    assert_eq!(count_calls(&host.adapter, StopTask), 0);
    assert!(rows(&host, &id, "task-stop.requested").is_empty());
    stop(&host).await;
}

/// "is refused where the provider cannot stop a single task"
#[rt::test]
async fn task_stop_is_refused_where_the_provider_cannot() {
    let (host, id) = with_workflow(None).await;
    refused(command(&host, &id, "task/stop", json!({ "taskId": WF })).await, "COMMAND_REJECTED");
    assert_eq!(count_calls(&host.adapter, StopTask), 0);
    stop(&host).await;
}

/// "a provider that fails the stop lands a failure row"
#[rt::test]
async fn a_provider_that_fails_the_stop_lands_a_failure_row() {
    let (host, id) = with_workflow(Some(true)).await;
    host.adapter.fail_next(ScriptedFailure::StopTask, Error::new("control request timed out"));
    send(&host, &id, "task/stop", json!({ "taskId": WF })).await;
    settle(&host).await;
    let failed = &rows(&host, &id, "provider.task.stop.failed")[0];
    assert_eq!(failed["tone"], "error");
    assert_eq!(failed["payload"]["targetTaskId"], WF);
    assert!(text(&failed["payload"]["detail"]).contains("timed out"));
    stop(&host).await;
}

// answering a question

/// "answers a message-mode (Codex async) question as a steered message, never over RPC"
#[rt::test]
async fn answers_a_message_mode_question_as_a_steered_message() {
    let host = test_host();
    let id = thread(&host).await;
    turn(&host, &id, "go").await;
    let before = sends(&host);
    open_question(&host, "codex-async:t:1", true, None, &id).await;
    settle(&host).await;
    send(&host, &id, "answer", json!({ "requestId": "codex-async:t:1", "answers": { "Which branch?": "main" } })).await;
    settle(&host).await;
    assert_eq!(
        count_calls(&host.adapter, RespondToUserInput),
        0,
        "the provider parked no request; an RPC reply would fail with 'no pending request'"
    );
    assert_eq!(sends(&host), before + 1, "the answer is delivered as a turn/steer");
    // Every question is ECHOED before its answer (T3 `decider.ts:1642-1660`): the provider parked no request, so the agent receives this as an ordinary
    // user turn and has nothing but the text to tell it what was answered. A bare "main" reads as arriving from nowhere.
    assert_eq!(last_turn(&host.adapter)["input"], "Which branch?\nmain");
    let echoed = messages(&host, &id).iter().any(|event| event["payload"]["text"] == "Which branch?\nmain");
    assert!(echoed, "the answer is a user message row");
    let closed = rows(&host, &id, "user-input.resolved").iter().any(|row| row["id"] == "async-answer:codex-async:t:1");
    assert!(closed, "the card closes through the same activity a dismissal writes");
    stop(&host).await;
}

/// "a message-mode answer after a host restart keeps the thread in plan mode"
#[rt::test]
async fn a_message_mode_answer_after_a_host_restart_keeps_plan_mode() {
    let first = test_host();
    let id = thread(&first).await;
    send(&first, &id, "turn", json!({ "input": "plan it", "interactionMode": "plan" })).await;
    settle(&first).await;
    open_question(&first, "codex-async:t:3", true, None, &id).await;
    end_turn(&first, &id).await;
    stop(&first).await;

    let next = create_test_host(TestHostOptions { store: Some(first.store.clone()), ..Default::default() });
    send(&next, &id, "answer", json!({ "requestId": "codex-async:t:3", "answers": { "Which branch?": "main" } })).await;
    settle(&next).await;
    assert_eq!(last_turn(&next.adapter)["interactionMode"], "plan");
    let thread = snapshot(&next, &id).await;
    assert_eq!(list(&thread["turns"]).last().unwrap()["interactionMode"], "plan");
    stop(&next).await;
}

/// "force-resolves a STRANDED native question when its turn ends — never a message-mode one"
///
/// T3 `ProviderRuntimeIngestion.ts:2330-2360`. A terminal turn cannot accept native-callback answers: the provider's request died with the turn, so a
/// card left open would keep the thread `waiting` and the composer blocked forever. A message-mode question may outlive its turn by design and must
/// survive.
#[rt::test]
async fn force_resolves_a_stranded_native_question_when_its_turn_ends() {
    let host = test_host();
    let id = thread(&host).await;
    let consumed = host.orchestrator.consume(host.adapter.clone());
    turn(&host, &id, "go").await;
    // The turn row exists to scope the cleanup by.
    let turn_id = text(&summary(&host, &id)["latestTurn"]["turnId"]).to_owned();
    open_question(&host, "native-strand", false, Some(&turn_id), &id).await;
    open_question(&host, "async-survivor", true, Some(&turn_id), &id).await;
    settle(&host).await;
    assert_eq!(summary(&host, &id)["hasPendingUserInput"], true);

    turn_boundary(&host, "turn.completed", &turn_id);
    settle(&host).await;
    assert_eq!(
        pluck(&rows(&host, &id, "user-input.resolved"), "/payload/requestId"),
        ["native-strand"],
        "only the blocked native callback is swept"
    );
    let open = pluck(list(&summary(&host, &id)["pendingRequests"]), "/requestId");
    assert!(open.contains(&json!("async-survivor")), "the async question outlives its turn");
    finish(&host, consumed).await;
}

async fn put_attachment(host: &TestHost, name: &str, mime_type: Option<&str>, source_path: &str) -> Value {
    let input = AttachmentPutInput {
        thread_id: "thread-1".to_owned(),
        name: name.to_owned(),
        mime_type: mime_type.map(str::to_owned),
        source_path: source_path.to_owned(),
    };
    rt::json::to_value(&host.store.put_attachment(input).await.unwrap())
}

/// "folds attachments into the answer text before the adapter sees it"
#[rt::test]
async fn folds_attachments_into_the_answer_text() {
    let host = test_host();
    let id = thread(&host).await;
    send(&host, &id, "turn", json!({ "input": "go" })).await;
    open_question(&host, "q-1", false, None, &id).await;
    settle(&host).await;
    let notes = put_attachment(&host, "notes.md", None, "/tmp/notes.md").await;
    let answer = json!({
        "requestId": "q-1", "answers": { "Which branch?": "main" }, "attachmentsByQuestionId": { "Which branch?": [notes] },
    });
    send(&host, &id, "answer", answer).await;
    settle(&host).await;
    // The same `Attached file: <name> (<absolute path>)` line a message-mode echo prints.
    let answers = &details(&host.adapter, RespondToUserInput)[0]["answers"];
    assert_eq!(answers["Which branch?"], "main\n\nAttached file: notes.md (/tmp/notes.md)");
    // The question text is persisted so an answered card renders without the original request.
    let persisted = &events(&host, &id, "thread.user-input-response-requested")[0];
    assert_eq!(persisted["payload"]["questionTextById"], json!({ "Which branch?": "Which branch?" }));
    stop(&host).await;
}

/// "keeps a multi-select answer's selections when files ride along, and the array when none do"
#[rt::test]
async fn keeps_a_multi_select_answers_selections() {
    let host = test_host();
    let id = thread(&host).await;
    send(&host, &id, "turn", json!({ "input": "go" })).await;
    open_question(&host, "q-multi", false, None, &id).await;
    settle(&host).await;
    let notes = put_attachment(&host, "notes.md", None, "/tmp/notes.md").await;
    let answer = json!({
        "requestId": "q-multi", "answers": { "Which branch?": ["main", "dev"], "Which remote?": ["origin", "upstream"] },
        "attachmentsByQuestionId": { "Which branch?": [notes] },
    });
    send(&host, &id, "answer", answer).await;
    settle(&host).await;
    let answers = &details(&host.adapter, RespondToUserInput)[0]["answers"];
    // The selections survive as the array, so an adapter still matches each to its option, and the file's line rides as one more entry after them.
    assert_eq!(answers["Which branch?"], json!(["main", "dev", "Attached file: notes.md (/tmp/notes.md)"]));
    // No file on this one: the array reaches the adapter untouched.
    assert_eq!(answers["Which remote?"], json!(["origin", "upstream"]));
    stop(&host).await;
}

// the summary fields

/// "reports pending approvals, questions and the latest turn"
#[rt::test]
async fn reports_pending_approvals_questions_and_the_latest_turn() {
    let host = test_host();
    let id = thread(&host).await;
    turn(&host, &id, "go").await;
    let initial = summary(&host, &id);
    assert_eq!(initial["hasPendingApprovals"], false);
    assert_eq!(initial["hasPendingUserInput"], false);
    assert_eq!(initial["hasActionableProposedPlan"], false);
    assert_eq!(initial.get("backgroundLiveness"), Some(&Value::Null));
    assert_eq!(initial["chatSessionStatus"], "running");
    assert_eq!(initial["latestTurn"]["turnId"], "turn-1");
    assert_eq!(initial["latestTurn"]["state"], "running");
    assert_eq!(initial["latestTurn"].get("completedAt"), Some(&Value::Null));
    assert_eq!(initial["pendingRequests"], json!([]));

    open_approval(&host, "req-1", &id).await;
    open_question(&host, "q-1", true, None, &id).await;
    settle(&host).await;
    let pending = summary(&host, &id);
    assert_eq!(pending["hasPendingApprovals"], true);
    assert_eq!(pending["hasPendingUserInput"], true);
    // The ids and labels `agentChat.pending` needs: a boolean says that something is pending, not which.
    let named: Vec<_> = list(&pending["pendingRequests"]).iter().map(|each| (text(&each["requestId"]), text(&each["kind"]))).collect();
    assert_eq!(named, [("req-1", "approval"), ("q-1", "question")]);
    stop(&host).await;
}

// the ingestion hooks

async fn ingest_diff(host: &TestHost, turn_id: &str) {
    let orchestrator = Rc::downgrade(&host.orchestrator);
    let placeholder = Rc::new(move |input: PlaceholderCheckpointInput| {
        Ok(orchestrator.upgrade().and_then(|orchestrator| orchestrator.placeholder_checkpoint(&input.thread_id, &input.turn_id)))
    });
    let ingestion = create_ingestion(IngestionOptions { placeholder_checkpoint: Some(placeholder), ..ingestion_options(host) });
    let more = json!({ "eventId": format!("diff:{turn_id}"), "turnId": turn_id, "payload": { "unifiedDiff": "diff --git a/a b/a" } });
    ingestion.ingest(Rc::new(runtime_event(host, "thread-1", "turn.diff.updated", more))).await.unwrap();
    ingestion.drain(Default::default()).await.unwrap();
}
/// Each checkpoint's turn, count and status.
async fn checkpoints(host: &TestHost) -> Vec<(String, i64, String)> {
    let thread = snapshot(host, "thread-1").await;
    let of = |each: &Value| {
        (text(&each["turnId"]).to_owned(), each["checkpointTurnCount"].as_i64().unwrap(), text(&each["status"]).to_owned())
    };
    list(&thread["checkpoints"]).iter().map(of).collect()
}

/// "the client's first-message seed writes the title without marking it manual"
#[rt::test]
async fn the_first_message_seed_does_not_mark_the_title_manual() {
    let host = test_host();
    let id = thread(&host).await;
    let retitle = async |title: &str, seed: bool| {
        let input = UpdateThreadInput { title: Some(title.to_owned()), seed };
        host.orchestrator.update_thread(&id, input).await.unwrap();
        settle(&host).await;
        host.orchestrator.thread_context(&id).unwrap().title_manual
    };
    // the client seeds every thread's title from its first message through this same route. Treating that as a rename marked EVERY real thread
    // manually-renamed, so a provider's generated name could never land.
    assert!(!retitle("fix the login bug", true).await);
    // …and a rename the user actually typed still locks it, seed or no seed.
    assert!(retitle("Mine", false).await);
    stop(&host).await;
}

/// "a provider diff opens a placeholder only for the currently running turn"
#[rt::test]
async fn a_provider_diff_opens_a_placeholder_for_the_running_turn_only() {
    let host = test_host();
    let id = thread(&host).await;
    ingest_diff(&host, "turn-1").await;
    assert!(checkpoints(&host).await.is_empty());
    turn(&host, &id, "go").await;
    ingest_diff(&host, "stale-turn").await;
    assert!(checkpoints(&host).await.is_empty());
    ingest_diff(&host, "turn-1").await;
    assert_eq!(checkpoints(&host).await, [("turn-1".to_owned(), 1, "missing".to_owned())]);
    stop(&host).await;
}

/// "a provider diff uses the third turn ordinal when earlier turns have no checkpoints"
#[rt::test]
async fn a_provider_diff_uses_the_turns_ordinal() {
    let host = test_host();
    let id = thread(&host).await;
    seed_turn(&host, "p-1", SETTLED).await;
    seed_turn(&host, "p-2", SETTLED).await;
    turn(&host, &id, "third").await;
    ingest_diff(&host, "turn-1").await;
    let counts: Vec<_> = checkpoints(&host).await.into_iter().map(|(turn_id, count, _)| (turn_id, count)).collect();
    assert_eq!(counts, [("turn-1".to_owned(), 3)]);
    stop(&host).await;
}

/// "keeps each thread's live usage for its summary, and moves the snapshot only for the system login"
#[rt::test]
async fn keeps_each_threads_live_usage_for_its_summary() {
    let host = test_host();
    let applied: Rc<RefCell<Vec<String>>> = Rc::default();
    let into = applied.clone();
    host.snapshots.on_usage_limits.set(Rc::new(move |_, event| into.borrow_mut().push(event.thread_id.clone())));
    let create = async |thread_id: &str, home: AccountHomeKind, account_id: &str| {
        let input = TestThreadInput {
            thread_id: Some(thread_id.to_owned()),
            home: Some(home),
            account_id: Some(account_id.to_owned()),
            ..Default::default()
        };
        let id = host.create_thread(input).await.unwrap();
        read(&host, &id, None).await;
        id
    };
    let on_account = create("t-account", AccountHomeKind::Account, "acc-7").await;
    let on_system = create("t-system", AccountHomeKind::System, "").await;
    let observe = |thread_id: &str, window: Value| {
        let more = json!({ "payload": { "limits": { "windows": [window] } } });
        host.orchestrator.on_account_event(&runtime_event(&host, thread_id, "account.rate-limits.updated", more));
    };
    observe(&on_account, json!({ "id": "session", "kind": "session", "label": "Session", "usedPercent": 4 }));
    observe(&on_account, json!({ "id": "weekly_all", "kind": "weekly", "label": "Weekly", "usedPercent": 16 }));
    observe(&on_system, json!({ "id": "session", "kind": "session", "label": "Session", "usedPercent": 50 }));
    let usage = summary(&host, &on_account)["usageLimits"].clone();
    assert_eq!(usage["home"], "account");
    assert_eq!(usage["accountId"], "acc-7");
    assert_eq!(usage["observedAt"], host.clock.now_iso());
    let windows: Vec<_> = list(&usage["windows"]).iter().map(|window| (text(&window["id"]), window["usedPercent"].as_f64().unwrap())).collect();
    assert_eq!(windows, [("session", 4.0), ("weekly_all", 16.0)]);
    // A managed account's numbers are not the system login's: only that thread moved the snapshot.
    assert_eq!(*applied.borrow(), [on_system.clone()]);
    assert_eq!(summary(&host, &on_system)["usageLimits"]["home"], "system");
    stop(&host).await;
}

// the launch config

fn env<const N: usize>(entries: [(&str, &str); N]) -> Option<IndexMap<String, String>> {
    Some(entries.into_iter().map(|(name, value)| (name.to_owned(), value.to_owned())).collect())
}
fn launch_config(host: &TestHost, thread_id: &str) -> Value {
    rt::json::to_value(&host.orchestrator.launch_config(thread_id).map(|config| (*config).clone()))
}

/// "persists the launcher env at create and hands it back for the child's env"
#[rt::test]
async fn persists_the_launcher_env_at_create() {
    let host = test_host();
    let input = TestThreadInput {
        ref_id: Some("claude".to_owned()),
        home: Some(AccountHomeKind::Account),
        launch_env: env([("ANTHROPIC_BASE_URL", "http://127.0.0.1:9"), ("CLAUDE_CODE_MAX_RETRIES", "3")]),
        unset_env: Some(vec!["ANTHROPIC_API_KEY".to_owned()]),
        home_path: Some("/var/lib/orquester/daemon/agent-accounts/claude/acc1/home".to_owned()),
        ..Default::default()
    };
    let id = host.create_thread(input).await.unwrap();
    assert_eq!(
        launch_config(&host, &id),
        json!({
            "launchEnv": { "ANTHROPIC_BASE_URL": "http://127.0.0.1:9", "CLAUDE_CODE_MAX_RETRIES": "3" },
            "unsetEnv": ["ANTHROPIC_API_KEY"],
            "homePath": "/var/lib/orquester/daemon/agent-accounts/claude/acc1/home",
        })
    );
    // Written before the thread exists on the wire, so the very first turn already sees it.
    assert_eq!(launch_config(&host, "unknown"), Value::Null);
    stop(&host).await;
}

/// "refuses a create whose launch config cannot be saved, and the same create goes through later"
#[rt::test]
async fn refuses_a_create_whose_launch_config_cannot_be_saved() {
    let host = test_host();
    let request = || TestThreadInput { thread_id: Some("thread-1".to_owned()), launch_env: env([("A", "1")]), ..Default::default() };
    *host.launch_configs.save_failure.borrow_mut() = Some("disk full".to_owned());
    let error = host.create_thread(request()).await.unwrap_err();
    assert!(error.message().contains("disk full"), "{error}");
    assert!(log(&host, "thread-1").is_empty());
    assert_eq!(launch_config(&host, "thread-1"), Value::Null);
    *host.launch_configs.save_failure.borrow_mut() = None;
    host.create_thread(request()).await.unwrap();
    assert_eq!(pluck(&log(&host, "thread-1"), "/type"), ["thread.created"]);
    assert_eq!(launch_config(&host, "thread-1"), json!({ "launchEnv": { "A": "1" } }));
    stop(&host).await;
}

/// "resolves a project's launcher env for OpenCode's shared server"
#[rt::test]
async fn resolves_a_projects_launcher_env() {
    let host = create_test_host(with_adapter(&scripted(AgentAdapterId::Opencode)));
    let input = TestThreadInput {
        thread_id: Some("thread-1".to_owned()),
        ref_id: Some("opencode".to_owned()),
        cwd: Some("/work/project".to_owned()),
        launch_env: env([("OPENCODE_CONFIG_CONTENT", r#"{"provider":{}}"#)]),
        ..Default::default()
    };
    host.create_thread(input).await.unwrap();
    // The server is per PROJECT and belongs to no single thread.
    let config = host.orchestrator.launch_config_for_cwd("/work/project").unwrap();
    assert_eq!(config.launch_env, env([("OPENCODE_CONFIG_CONTENT", r#"{"provider":{}}"#)]));
    assert!(host.orchestrator.launch_config_for_cwd("/work/elsewhere").is_none());
    stop(&host).await;
}

/// "survives a host restart — the daemon sends it once, at create"
#[rt::test]
async fn the_launch_config_survives_a_host_restart() {
    let first = test_host();
    let input = TestThreadInput {
        ref_id: Some("claude".to_owned()),
        home: Some(AccountHomeKind::Account),
        launch_env: env([("CLAUDE_CODE_MAX_RETRIES", "3")]),
        home_path: Some("/home/account".to_owned()),
        ..Default::default()
    };
    let id = first.create_thread(input).await.unwrap();
    stop(&first).await;

    // A new host over the same store and the same on-disk launch config: the thread is only loaded lazily, by the first command.
    let options =
        TestHostOptions { store: Some(first.store.clone()), launch_configs: Some(first.launch_configs.clone()), ..Default::default() };
    let next = create_test_host(options);
    turn(&next, &id, "go").await;
    assert_eq!(launch_config(&next, &id)["launchEnv"], json!({ "CLAUDE_CODE_MAX_RETRIES": "3" }));
    // …and the daemon's resolved home is what reaches `startSession`.
    let start = last_start(&next.adapter);
    assert_eq!(start["home"]["path"], "/home/account");
    assert_eq!(start["home"]["kind"], "account");
    stop(&next).await;
}

/// "hands a thread's keyed server to every session start, across a host restart"
#[rt::test]
async fn hands_a_threads_keyed_server_to_every_session_start() {
    let pool = json!({ "key": "profile-a", "env": { "XDG_CONFIG_HOME": "/profiles/a/xdg" }, "unsetEnv": ["X"] });
    let opencode = scripted(AgentAdapterId::Opencode);
    let first = create_test_host(with_adapter(&opencode));
    let input = |thread_id: &str, server_pool: Option<HostThreadServerPool>| TestThreadInput {
        thread_id: Some(thread_id.to_owned()),
        ref_id: Some("opencode".to_owned()),
        home: Some(AccountHomeKind::System),
        server_pool,
        ..Default::default()
    };
    let keyed = first.create_thread(input("keyed", Some(rt::json::from_value(pool.clone()).unwrap()))).await.unwrap();
    let plain = first.create_thread(input("plain", None)).await.unwrap();
    turn(&first, &keyed, "go").await;
    assert_eq!(last_start(&opencode)["serverPool"], pool);
    assert_eq!(launch_config(&first, &keyed)["serverPool"], pool);
    turn(&first, &plain, "go").await;
    let start = last_start(&opencode);
    assert_eq!(start["threadId"], plain);
    assert_eq!(start.get("serverPool"), None, "no spec: the global server");
    stop(&first).await;

    // A host started after a restart only has `launch.json` to go on.
    let reopened = scripted(AgentAdapterId::Opencode);
    let next = create_test_host(TestHostOptions {
        store: Some(first.store.clone()),
        launch_configs: Some(first.launch_configs.clone()),
        ..with_adapter(&reopened)
    });
    turn(&next, &keyed, "again").await;
    let start = last_start(&reopened);
    assert_eq!(start["threadId"], keyed);
    assert_eq!(start["serverPool"], pool);
    stop(&next).await;
}

// runtime events

/// "feeds the liveness registry and clears it on session.exited"
#[rt::test]
async fn feeds_the_liveness_registry_and_clears_it_on_exit() {
    let host = test_host();
    let id = thread(&host).await;
    turn(&host, &id, "go").await;
    let consumed = host.orchestrator.consume(host.adapter.clone());
    emit(&host, &id, "task.started", json!({ "payload": { "taskId": "t1", "taskType": "subagent" } }));
    immediate().await;
    assert_eq!(liveness(&host, &id), "working");
    emit(&host, &id, "session.exited", json!({ "payload": { "recoverable": false, "exitKind": "error" } }));
    immediate().await;
    assert_eq!(liveness(&host, &id), Value::Null);
    finish(&host, consumed).await;
}

/// "reports threads with live background work for the drain-restart, and drops them on session.exited"
///
/// `GET /health` carries these next to `activeTurnThreadIds`: a subagent fleet that outlives its turn is work a host restart would kill.
#[rt::test]
async fn reports_threads_with_live_background_work() {
    let host = test_host();
    let id = thread(&host).await;
    turn(&host, &id, "go").await;
    let consumed = host.orchestrator.consume(host.adapter.clone());
    let live_after = async |r#type: &str, payload: Value| {
        emit(&host, &id, r#type, json!({ "payload": payload }));
        immediate().await;
        host.orchestrator.background_work_thread_ids()
    };
    assert!(host.orchestrator.background_work_thread_ids().is_empty());
    assert_eq!(live_after("task.started", json!({ "taskId": "t1", "taskType": "subagent" })).await, [id.clone()]);
    let done = json!({ "taskId": "t1", "taskType": "subagent", "status": "completed" });
    assert!(live_after("task.completed", done).await.is_empty(), "a finished fleet frees the drain");
    assert_eq!(live_after("task.started", json!({ "taskId": "t2", "taskType": "subagent" })).await, [id.clone()]);
    let exited = json!({ "recoverable": false, "exitKind": "error" });
    assert!(live_after("session.exited", exited).await.is_empty(), "a dead session has no live work");
    finish(&host, consumed).await;
}

// fold-ops: the chunked fold

/// `count` parent-visible activity rows for `turn_id`, numbered from `from`, in one batch through the sink like ingestion.
async fn bulk_activities(host: &TestHost, turn_id: Option<&str>, count: usize, thread_id: &str, from: usize) {
    let prefix = turn_id.unwrap_or("turnless");
    let row = |index: usize| {
        let id = format!("{prefix}-bulk-{index}");
        let summary = format!("row {index} of {prefix}");
        let row = activity(host, &id, "info", "runtime.warning", &summary, json!({ "turnId": turn_id }));
        sink_event(host, thread_id, &id, "thread.activity-appended", json!({ "activity": row }))
    };
    host.orchestrator.ingestion_sink(thread_id, (from..from + count).map(row).collect()).await.unwrap();
}

/// "a long cold fold yields to the event loop and retains the final activity"
#[rt::test]
async fn a_long_cold_fold_yields_to_the_event_loop() {
    let host = test_host();
    let id = thread(&host).await;
    bulk_activities(&host, None, 600, &id, 0).await;
    let ticked = Rc::new(Cell::new(false));
    let into = ticked.clone();
    rt::spawn(async move {
        rt::promise::tick().await;
        into.set(true);
    })
    .detach();
    let log = host.store.logs.borrow()[&id].clone();
    let state = apply_events_chunked(create_empty_thread_state(), &log).await;
    assert!(ticked.get(), "a health probe can run during a long cold fold");
    assert_eq!(state.head.unwrap().title, "Test thread");
    assert!(state.items.iter().any(|item| item.id() == "turnless-bulk-599"));
    stop(&host).await;
}

// the fold snapshot

fn ids(items: &Value) -> Vec<String> {
    list(items).iter().map(|item| text(&item["id"]).to_owned()).collect()
}
fn on_store(store: &Rc<FakeThreadStore>) -> TestHost {
    create_test_host(TestHostOptions { store: Some(store.clone()), ..Default::default() })
}
fn log_length(host: &TestHost, thread_id: &str) -> usize {
    host.store.logs.borrow()[thread_id].len()
}

/// Three settled turns with some rows each; the host is stopped, its store holds them and a snapshot.
async fn stopped_with_history() -> TestHost {
    let host = test_host();
    let id = thread(&host).await;
    for (turn_id, n) in [("h-1", 1), ("h-2", 2), ("h-3", 3)] {
        host.clock.advance(1_000);
        seed_turn(&host, turn_id, checkpointed(n)).await;
        bulk_activities(&host, Some(turn_id), 3, &id, 0).await;
    }
    settle(&host).await;
    stop(&host).await;
    host
}
/// Rewrite `state.json`, its head's title already "stale".
fn plant(host: &TestHost, rewrite: impl FnOnce(&mut Value)) {
    let mut snapshots = host.store.snapshots.borrow_mut();
    let file = &mut snapshots["thread-1"];
    assert!(file["state"]["head"].is_object());
    file["state"]["head"]["title"] = json!("stale");
    rewrite(file);
}

/// "restores events appended after a valid snapshot"
#[rt::test]
async fn restores_events_appended_after_a_valid_snapshot() {
    let first = stopped_with_history().await;
    let seq = first.store.snapshots.borrow()["thread-1"]["seq"].as_u64().unwrap() as usize;
    assert!(seq < log_length(&first, "thread-1"), "fixture has a log tail beyond its valid cache");
    let restored = on_store(&first.store);
    let thread = snapshot(&restored, "thread-1").await;
    assert_eq!(pluck(list(&thread["turns"]), "/turnId"), ["h-1", "h-2", "h-3"]);
    assert!(ids(&thread["items"]).contains(&"h-3-bulk-2".to_owned()));
    stop(&restored).await;
}

/// "discards a snapshot that no longer matches the log and folds the log from the top"
#[rt::test]
async fn discards_a_snapshot_that_no_longer_matches_the_log() {
    let plants: [fn(i64) -> i64; 2] = [
        // Points at a line that does not carry `seq + 1`.
        |_| 0,
        // Claims more of the log than there is.
        |log_bytes| log_bytes + 1_000_000,
    ];
    for log_bytes in plants {
        let first = stopped_with_history().await;
        plant(&first, |file| file["logBytes"] = json!(log_bytes(file["logBytes"].as_i64().unwrap())));
        let next = on_store(&first.store);
        let thread = snapshot(&next, "thread-1").await;
        assert_eq!(thread["head"]["title"], "Test thread", "the log wins");
        assert_eq!(thread["seq"], log_length(&first, "thread-1"));
        stop(&next).await;
    }
}

/// "discards a snapshot whose orchestrator extras are missing or malformed"
#[rt::test]
async fn discards_a_snapshot_whose_extras_are_malformed() {
    let first = stopped_with_history().await;
    plant(&first, |file| file["extras"] = json!({ "revertedTo": "two", "titleManual": true }));
    let next = on_store(&first.store);
    assert_eq!(snapshot(&next, "thread-1").await["head"]["title"], "Test thread");
    stop(&next).await;
}

/// "a snapshot that cannot be written never fails the command"
#[rt::test]
async fn a_snapshot_that_cannot_be_written_never_fails_the_command() {
    let host = test_host();
    let id = thread(&host).await;
    host.store.overrides.save_fold_snapshot.set(Rc::new(|_| Promise::resolved(Err(Error::new("disk is full")))));
    turn(&host, &id, "hello").await;
    assert!(!messages(&host, &id).is_empty());
    assert_eq!(last_turn(&host.adapter)["input"], "hello");
    stop(&host).await;
}

/// "carries the manual title and the revert guard as the log derives them"
#[rt::test]
async fn carries_the_manual_title_and_the_revert_guard() {
    let host = test_host();
    let id = thread(&host).await;
    let title = UpdateThreadInput { title: Some("Mine".to_owned()), seed: false };
    host.orchestrator.update_thread(&id, title).await.unwrap();
    for (turn_id, n) in [("g-1", 1), ("g-2", 2), ("g-3", 3)] {
        seed_turn(&host, turn_id, checkpointed(n)).await;
    }
    revert(&host, &id, 2).await;
    stop(&host).await;

    // A restart from that snapshot keeps both: a provider retitle does not win, and a late capture for a truncated turn is still dropped.
    let next = on_store(&host.store);
    read(&next, &id, None).await;
    assert!(next.orchestrator.thread_context(&id).unwrap().title_manual);
    // The truncated turn has no ordinal any more; its late capture falls back to the service's own counter, which is past the target.
    next.checkpoints.turn_count.set(3);
    let consumed = next.orchestrator.consume(next.adapter.clone());
    turn_boundary(&next, "turn.completed", "g-3");
    until(|| !turn_end_requests(&next).is_empty()).await;
    settle(&next).await;
    assert_eq!(captured_counts(&next, "g-3"), [3], "only the capture from before the revert");
    finish(&next, consumed).await;
}

// the thread index

/// A host on a real thread index, in a directory of its own.
struct Indexed {
    host: TestHost,
    index: Rc<dyn ThreadIndex>,
    logger: Rc<RecordingLogger>,
    dir: TempDir,
}
fn indexed_host() -> Indexed {
    let dir = temp_dir("orchestrator-index-");
    let logger = create_recording_logger();
    let index = create_thread_index(ThreadIndexOptions { file_path: dir.join("index.sqlite"), logger: logger.clone(), clock: None });
    assert!(index.available());
    let host = create_test_host(TestHostOptions { index: Some(index.clone()), ..Default::default() });
    Indexed { host, index, logger, dir }
}
impl Indexed {
    async fn finish(self) {
        stop(&self.host).await;
        self.index.stop().await;
    }
}
fn search(host: &TestHost, q: &str, limit: i64, project_path: Option<&str>) -> Value {
    let query = ThreadSearchQuery { q: q.to_owned(), limit: Some(limit), project_path: project_path.map(str::to_owned) };
    rt::json::to_value(&host.orchestrator.search_threads(query))
}
async fn history(host: &TestHost, thread_id: &str, query: ThreadHistoryQuery) -> Value {
    rt::json::to_value(&host.orchestrator.read_history(thread_id, query).await.unwrap())
}
fn before(cursor: &str) -> ThreadHistoryQuery {
    ThreadHistoryQuery { before: Some(cursor.to_owned()), ..Default::default() }
}
fn cursor(thread_id: &str, before_anchor_at: &str, before_turn_id: &str, before_seq: i64) -> String {
    encode_history_cursor(&HistoryCursor {
        thread_id: thread_id.to_owned(),
        before_anchor_at: before_anchor_at.to_owned(),
        before_turn_id: before_turn_id.to_owned(),
        before_seq: Some(before_seq),
    })
}

fn activity_ids(items: &Value) -> Vec<String> {
    list(items).iter().filter(|item| item["kind"] == "activity").map(|item| text(&item["id"]).to_owned()).collect()
}
fn message_ids(items: &Value) -> Vec<String> {
    list(items).iter().filter(|item| item["kind"] == "message").map(|item| text(&item["id"]).to_owned()).collect()
}
fn activity_counts(pages: &[Value]) -> Vec<usize> {
    pages.iter().map(|page| activity_ids(&page["items"]).len()).collect()
}
fn unique<T: std::hash::Hash + Eq + Clone>(values: &[T]) -> HashSet<T> {
    values.iter().cloned().collect()
}

/// Every page below `before` (a page's or a snapshot's `beforeCursor`), following each page's own cursor down.
async fn walk_history(host: &TestHost, thread_id: &str, before: &Value, turns: Option<i64>) -> Vec<Value> {
    let mut pages: Vec<Value> = vec![];
    let mut cursor = before.as_str().map(str::to_owned);
    while cursor.is_some() {
        assert!(pages.len() < 50, "paging terminates");
        let page = history(host, thread_id, ThreadHistoryQuery { before: cursor, turns, ..Default::default() }).await;
        cursor = page["page"]["beforeCursor"].as_str().map(str::to_owned);
        pages.push(page);
    }
    pages
}

/// The pages and the window between them hold every activity the log ever appended, no activity on two pages, and no message on two pages. A page may
/// repeat only the window's OLDEST activities, only at the newest page's newest end, and at most a slack's worth: under batch retention the window
/// holds up to `ACTIVITY_RETENTION_SLACK` rows past its positional boundary between trims, and the client
/// renders such a row once.
fn assert_lossless(host: &TestHost, thread_id: &str, window: &Value, pages: &[Value]) {
    let every: HashSet<String> = activities(host, thread_id).iter().map(|row| text(&row["id"]).to_owned()).collect();
    let in_window = activity_ids(window);
    let paged: Vec<String> = pages.iter().flat_map(|page| activity_ids(&page["items"])).collect();
    assert_eq!(unique(&paged).len(), paged.len(), "no activity on two pages");
    let windowed = unique(&in_window);
    let repeated: Vec<String> = paged.iter().filter(|id| windowed.contains(*id)).cloned().collect();
    assert!(repeated.len() <= ACTIVITY_RETENTION_SLACK, "a page repeats at most a slack's worth of the window");
    assert_eq!(repeated, in_window[..repeated.len()], "only the window's oldest rows");
    let newest = pages.first().map(|page| activity_ids(&page["items"])).unwrap_or_default();
    assert!(newest.ends_with(&repeated), "…and only at the newest page's newest end");
    assert_eq!(paged.into_iter().chain(in_window).collect::<HashSet<_>>(), every, "nothing is lost");
    let messages: Vec<String> = pages.iter().flat_map(|page| message_ids(&page["items"])).collect();
    assert_eq!(unique(&messages).len(), messages.len(), "no message on two pages");
}

/// The window's positional start: the oldest of its newest `ACTIVITY_RETENTION_LIMIT` parent rows.
fn window_first(window: &Value) -> String {
    let parents: Vec<&Value> = list(window).iter().filter(|item| item["kind"] == "activity" && item.get("agentId").is_none()).collect();
    assert!(parents.len() >= ACTIVITY_RETENTION_LIMIT, "the window is full");
    text(&parents[parents.len() - ACTIVITY_RETENTION_LIMIT]["id"]).to_owned()
}

/// Every page names the row it ends at: the first page the window's first row, every older page the first row of the page above it; what the client
/// needs to keep the timeline in log order.
fn assert_page_ends(window: &Value, pages: &[Value]) {
    assert_eq!(pages[0]["page"]["endItemId"], window_first(window), "the first page ends at the window");
    for (at, pair) in pages.windows(2).enumerate() {
        assert_eq!(pair[1]["page"]["endItemId"], pair[0]["items"][0]["id"], "page {} ends where page {at} begins", at + 1);
    }
}

/// "an index that throws never fails the command whose events landed"
///
/// Here `observe` answers nothing that can fail: what fails is each of its writes, its table being gone.
#[rt::test]
async fn an_index_that_fails_never_fails_the_command() {
    let indexed = indexed_host();
    let file = Database::open(&indexed.dir.join("index.sqlite"), Default::default()).unwrap();
    file.exec("DROP TABLE items; DROP TABLE turns").unwrap();
    file.close().unwrap();
    let id = thread(&indexed.host).await;
    turn(&indexed.host, &id, "hello").await;
    assert_eq!(events(&indexed.host, &id, "thread.turn-start-requested").len(), 1);
    indexed.index.drain().await;
    assert!(indexed.logger.entries.borrow().iter().any(|entry| entry.level == "warn"), "the index did fail");
    indexed.finish().await;
}

/// "drops a deleted thread's rows"
#[rt::test]
async fn drops_a_deleted_threads_rows() {
    let indexed = indexed_host();
    let host = &indexed.host;
    let id = thread(host).await;
    turn(host, &id, "uniquedeleteterm").await;
    indexed.index.drain().await;
    assert_eq!(list(&search(host, "uniquedeleteterm", 5, None)["hits"]).len(), 1);
    host.orchestrator.delete_thread(&id).await.unwrap();
    indexed.index.drain().await;
    assert_eq!(search(host, "uniquedeleteterm", 5, None)["hits"], json!([]));
    indexed.finish().await;
}

/// "offers older history exactly when the window has evicted an indexed activity"
#[rt::test]
async fn offers_older_history_exactly_when_the_window_has_evicted() {
    let indexed = indexed_host();
    let host = &indexed.host;
    let id = thread(host).await;
    seed_turn(host, "f-1", SETTLED).await;
    // Batch retention lets the window grow past its limit before the first trim. As long as every row is still
    // there, there is nothing older to offer, however many rows it holds.
    let nothing_older = json!({ "indexed": true, "hasOlder": false, "beforeCursor": null, "oldestRetainedOrdinal": 1, "totalTurns": 1 });
    bulk_activities(host, Some("f-1"), ACTIVITY_RETENTION_LIMIT, &id, 0).await;
    let mut appended = ACTIVITY_RETENTION_LIMIT;
    let mut evicted = snapshot(host, &id).await;
    while list(&evicted["items"]).iter().any(|item| item["id"] == "f-1-bulk-0") {
        assert_eq!(evicted["history"], nothing_older, "{appended} rows, none evicted");
        assert!(appended <= ACTIVITY_RETENTION_LIMIT + ACTIVITY_RETENTION_SLACK, "the first trim comes within the slack");
        bulk_activities(host, Some("f-1"), 1, &id, appended).await;
        appended += 1;
        evicted = snapshot(host, &id).await;
    }

    // The first trim: history begins at the window's positional start, the oldest of its newest ACTIVITY_RETENTION_LIMIT parent rows.
    let f1 = list(&evicted["turns"]).iter().find(|turn| turn["turnId"] == "f-1").unwrap();
    let window_start = indexed.index.item_position(&id, &window_first(&evicted["items"])).unwrap();
    assert_eq!(
        evicted["history"],
        json!({
            "indexed": true, "hasOlder": true, "beforeCursor": cursor(&id, text(&f1["requestedAt"]), "f-1", window_start.seq),
            "oldestRetainedOrdinal": 1, "totalTurns": 1,
        })
    );
    indexed.finish().await;
}

/// "stamps an unindexed snapshot `indexed: false`, and refuses history with INDEX_UNAVAILABLE"
#[rt::test]
async fn an_unindexed_snapshot_says_so_and_history_is_refused() {
    for index in [None, Some(create_unavailable_thread_index())] {
        let host = create_test_host(TestHostOptions { index, ..Default::default() });
        let id = thread(&host).await;
        seed_turn(&host, "u-1", SETTLED).await;
        assert_eq!(
            snapshot(&host, &id).await["history"],
            json!({ "indexed": false, "hasOlder": false, "beforeCursor": null, "oldestRetainedOrdinal": null, "totalTurns": 0 })
        );
        let refusal = refused(host.orchestrator.read_history(&id, Default::default()).await, "INDEX_UNAVAILABLE");
        assert_eq!(refusal.status(), 503);
        stop(&host).await;
    }
}

/// "a failed index read is INDEX_UNAVAILABLE, never the end of the history or an empty search"
#[rt::test]
async fn a_failed_index_read_is_index_unavailable() {
    let indexed = indexed_host();
    let host = &indexed.host;
    let id = thread(host).await;
    seed_turn(host, "d-1", SETTLED).await;
    bulk_activities(host, Some("d-1"), 600, &id, 0).await;
    let bounds = snapshot(host, &id).await["history"].clone();
    assert_eq!(bounds["hasOlder"], true);
    let page = history(host, &id, Default::default()).await;

    // Another connection takes the index's tables away under it: its reads fail, the file stays open.
    let damaging = Database::new(&indexed.dir.join("index.sqlite")).unwrap();
    damaging.exec("ALTER TABLE items RENAME TO lost_items; ALTER TABLE threads RENAME TO lost_threads;").unwrap();
    assert!(indexed.index.available());
    assert_eq!(snapshot(host, &id).await["history"]["indexed"], false);
    let refusal = refused(host.orchestrator.read_history(&id, Default::default()).await, "INDEX_UNAVAILABLE");
    assert_eq!(refusal.status(), 503);
    assert_eq!(search(host, "hello", 5, None)["indexed"], false);

    damaging.exec("ALTER TABLE lost_items RENAME TO items; ALTER TABLE lost_threads RENAME TO threads;").unwrap();
    damaging.close().unwrap();
    assert_eq!(snapshot(host, &id).await["history"], bounds);
    assert_eq!(history(host, &id, Default::default()).await, page, "the same request answers again");
    indexed.finish().await;
}

/// "a history block that does not read back whole is INDEX_UNAVAILABLE, never the end of the history"
#[rt::test]
async fn a_history_block_that_does_not_read_back_whole_is_index_unavailable() {
    let indexed = indexed_host();
    let host = &indexed.host;
    let id = thread(host).await;
    seed_turn(host, "h-1", SETTLED).await;
    bulk_activities(host, Some("h-1"), 600, &id, 0).await;
    host.store.truncate_at(&id, 0);
    let refusal = refused(host.orchestrator.read_history(&id, Default::default()).await, "INDEX_UNAVAILABLE");
    assert_eq!(refusal.status(), 503);
    host.store.truncate_at(&id, usize::MAX);
    assert!(!list(&history(host, &id, Default::default()).await["items"]).is_empty(), "the same request answers again");
    indexed.finish().await;
}

/// "walks one monster turn back in blocks of 400 — contiguous, lossless, no row twice"
#[rt::test]
async fn walks_one_monster_turn_back_in_blocks_of_400() {
    let indexed = indexed_host();
    let host = &indexed.host;
    let id = thread(host).await;
    seed_turn(host, "m-1", RUNNING).await;
    bulk_activities(host, Some("m-1"), 1_500, &id, 0).await;
    let thread = snapshot(host, &id).await;
    assert_eq!(thread["history"]["hasOlder"], true);

    let pages = walk_history(host, &id, &thread["history"]["beforeCursor"], None).await;
    assert_eq!(activity_counts(&pages), [400, 400, 200]);
    for page in &pages {
        assert_eq!(pluck(list(&page["turns"]), "/turnId"), ["m-1"], "turns describe the block");
    }
    assert_lossless(host, &id, &thread["items"], &pages);
    assert_page_ends(&thread["items"], &pages);
    // The oldest block reaches the log's start: the turn's own prompt.
    let oldest = pages.last().unwrap();
    assert!(message_ids(&oldest["items"]).contains(&"user:m-1".to_owned()));
    assert_eq!(oldest["page"]["beforeCursor"], Value::Null);

    // A malformed or foreign cursor is a first-page request.
    for foreign in ["not a cursor".to_owned(), cursor("other", "x", "y", 3)] {
        assert_eq!(history(host, &id, before(&foreign)).await, pages[0]);
    }
    assert_eq!(history(host, &id, Default::default()).await, pages[0]);
    indexed.finish().await;
}

/// "delivers a message streamed across a block boundary whole, on exactly one page"
#[rt::test]
async fn delivers_a_message_streamed_across_a_block_boundary_whole() {
    let indexed = indexed_host();
    let host = &indexed.host;
    let id = thread(host).await;
    seed_turn(host, "c-1", RUNNING).await;
    // 1 000 rows: the window keeps #500..#999, the first block is #100..#499, so its start (#100) falls inside the message streamed around it.
    let chunk = async |text: &str, streaming: bool| {
        let event_id = format!("streamed:{}", if text.is_empty() { "close" } else { text });
        let payload = json!({ "messageId": "streamed", "role": "assistant", "text": text, "streaming": streaming, "turnId": "c-1" });
        ingest(host, &id, &event_id, "thread.message-sent", payload).await;
    };
    let rows = async |count: usize, from: usize| bulk_activities(host, Some("c-1"), count, &id, from).await;
    rows(95, 0).await;
    chunk("one ", true).await;
    rows(3, 95).await;
    chunk("two ", true).await;
    rows(5, 98).await;
    chunk("three ", true).await;
    rows(3, 103).await;
    chunk("", false).await;
    rows(894, 106).await;

    let thread = snapshot(host, &id).await;
    let pages = walk_history(host, &id, &thread["history"]["beforeCursor"], None).await;
    let streamed: Vec<&Value> =
        pages.iter().filter_map(|page| list(&page["items"]).iter().find(|item| item["id"] == "streamed")).collect();
    assert_eq!(streamed.len(), 1, "on exactly one page");
    assert_eq!(streamed[0]["kind"], "message");
    assert_eq!(streamed[0]["text"], "one two three ");
    assert_lossless(host, &id, &thread["items"], &pages);
    assert_page_ends(&thread["items"], &pages);
    indexed.finish().await;
}

/// Each page's turns, with their ordinals.
fn turns_of(page: &Value) -> Vec<(&str, i64)> {
    list(&page["turns"]).iter().map(|turn| (text(&turn["turnId"]), turn["ordinal"].as_i64().unwrap())).collect()
}

/// "walks back across turn boundaries, and honours the `turns` soft cap"
#[rt::test]
async fn walks_back_across_turn_boundaries() {
    let indexed = indexed_host();
    let host = &indexed.host;
    let id = thread(host).await;
    for (turn_id, n) in [("t-1", 1), ("t-2", 2), ("t-3", 3)] {
        host.clock.advance(1_000);
        seed_turn(host, turn_id, checkpointed(n)).await;
        bulk_activities(host, Some(turn_id), 350, &id, 0).await;
    }
    let thread = snapshot(host, &id).await;
    // The window holds t-2's last 150 rows and all of t-3's.
    assert_eq!(thread["history"]["oldestRetainedOrdinal"], 2);

    let pages = walk_history(host, &id, &thread["history"]["beforeCursor"], None).await;
    let turns: Vec<_> = pages.iter().map(turns_of).collect();
    assert_eq!(turns, [vec![("t-1", 1), ("t-2", 2)], vec![("t-1", 1)]], "a block spans the t-1/t-2 boundary");
    assert_eq!(activity_counts(&pages), [400, 150]);
    assert_lossless(host, &id, &thread["items"], &pages);
    // Each seeded turn's checkpoint lands ahead of its rows: t-2's inside the first block, t-1's inside the second.
    let checkpoints: Vec<_> = pages.iter().map(|page| pluck(list(&page["checkpoints"]), "/turnId")).collect();
    assert_eq!(checkpoints, [[json!("t-2")], [json!("t-1")]]);

    // One turn per block: the first stops at t-2's opening prompt.
    let capped = walk_history(host, &id, &thread["history"]["beforeCursor"], Some(1)).await;
    let turns: Vec<_> = capped.iter().map(|page| pluck(list(&page["turns"]), "/turnId")).collect();
    assert_eq!(turns, [[json!("t-2")], [json!("t-1")]]);
    assert!(ids(&capped[0]["items"]).contains(&"user:t-2".to_owned()));
    assert_eq!(activity_counts(&capped), [200, 350]);
    assert_lossless(host, &id, &thread["items"], &capped);
    indexed.finish().await;
}

/// "leaves a revert's cut out of the block that spans it"
#[rt::test]
async fn leaves_a_reverts_cut_out_of_the_block() {
    let indexed = indexed_host();
    let host = &indexed.host;
    let id = thread(host).await;
    for (turn_id, n) in [("v-1", 1), ("v-2", 2), ("v-3", 3), ("v-4", 4)] {
        host.clock.advance(1_000);
        seed_turn(host, turn_id, checkpointed(n)).await;
        bulk_activities(host, Some(turn_id), 2, &id, 0).await;
    }
    revert(host, &id, 2).await;
    for turn_id in ["n-3", "n-4"] {
        host.clock.advance(1_000);
        seed_turn(host, turn_id, SETTLED).await;
        bulk_activities(host, Some(turn_id), 2, &id, 0).await;
    }
    let n4 = indexed.index.turn_by_id(&id, "n-4").unwrap();
    let row = indexed.index.item_position(&id, "n-4-bulk-0").unwrap();
    let page = history(host, &id, before(&cursor(&id, &n4.requested_at, "n-4", row.seq))).await;
    assert_eq!(turns_of(&page), [("v-1", 1), ("v-2", 2), ("n-3", 3), ("n-4", 4)]);
    assert_eq!(message_ids(&page["items"]), ["user:v-1", "user:v-2", "user:n-3", "user:n-4"]);
    assert!(!ids(&page["items"]).iter().any(|id| id.starts_with("v-3") || id.starts_with("v-4")));
    assert_eq!(page["page"]["beforeCursor"], Value::Null);
    indexed.finish().await;
}

/// "a page of a resumed, rewound thread holds every kept turn's prompt and nothing of a removed one"
#[rt::test]
async fn a_page_of_a_resumed_rewound_thread_holds_every_kept_prompt() {
    let indexed = indexed_host();
    let host = &indexed.host;
    let id = thread(host).await;
    let step = async |step: String, r#type: &str, payload: Value| ingest(host, &id, &step, r#type, payload).await;
    let prompt = |id: &str, turn_id: Option<&str>| json!({ "messageId": id, "role": "user", "text": format!("prompt {id}"), "streaming": false, "turnId": turn_id });
    // Requested before the history is replayed, so the live turn is the first by ordinal and the last in the log.
    step("live:message".to_owned(), "thread.message-sent", prompt("user:live", None)).await;
    let start = json!({ "turnId": null, "messageId": "user:live", "interactionMode": "default" });
    step("live:start".to_owned(), "thread.turn-start-requested", start).await;
    for turn_id in ["old-1", "old-2", "old-3"] {
        let message_id = format!("user:{turn_id}");
        step(format!("{turn_id}:message"), "thread.message-sent", prompt(&message_id, Some(turn_id))).await;
        bulk_activities(host, Some(turn_id), 2, &id, 0).await;
        let settled = json!({ "state": "completed", "completedAt": host.clock.now_iso() });
        let replayed = json!({ "turnId": turn_id, "messageId": message_id, "interactionMode": "default", "settled": settled });
        step(format!("{turn_id}:start"), "thread.turn-start-requested", replayed).await;
    }
    step("live:running".to_owned(), "thread.session-set", json!({ "session": { "status": "running", "activeTurnId": "live" } })).await;
    bulk_activities(host, Some("live"), 2, &id, 0).await;
    step("live:ready".to_owned(), "thread.session-set", json!({ "session": { "status": "ready", "activeTurnId": null } })).await;
    revert(host, &id, 3).await;
    indexed.index.drain().await;
    let live = indexed.index.turn_by_id(&id, "live").unwrap();
    let last_row = indexed.index.item_position(&id, "live-bulk-1").unwrap();
    assert_eq!(live.ordinal, 1);
    let page = async || history(host, &id, before(&cursor(&id, &live.requested_at, "live", last_row.seq))).await;
    assert_eq!(
        ids(&page().await["items"]),
        ["user:live", "user:old-1", "old-1-bulk-0", "old-1-bulk-1", "user:old-2", "old-2-bulk-0", "old-2-bulk-1", "live-bulk-0"]
    );
    // Only the live turn is kept: every removed one lies before it.
    revert(host, &id, 1).await;
    indexed.index.drain().await;
    assert_eq!(ids(&page().await["items"]), ["user:live", "live-bulk-0"]);
    indexed.finish().await;
}

/// "an old row retention keeps out of order does not pull the boundary back"
#[rt::test]
async fn an_old_kept_row_does_not_pull_the_boundary_back() {
    let indexed = indexed_host();
    let host = &indexed.host;
    let id = thread(host).await;
    seed_turn(host, "k-1", RUNNING).await;
    // A settled compaction marker, as ingestion writes the `compact_boundary`: exempt from the window, it outlives the rows around it, and must not
    // become where history begins.
    let marker = activity(host, "kept-marker", "info", "context-compaction", "Context compacted", json!({ "payload": { "state": "compacted" } }));
    push_activity(host, &id, marker).await;
    bulk_activities(host, Some("k-1"), 600, &id, 0).await;
    let thread = snapshot(host, &id).await;
    let kept = ids(&thread["items"]);
    assert!(kept.contains(&"kept-marker".to_owned()));
    assert!(!kept.contains(&"k-1-bulk-0".to_owned()), "the window has evicted");
    // The window's positional start (its newest 500 parent rows), whatever slack past them it still holds.
    let window_start = indexed.index.item_position(&id, "k-1-bulk-100").unwrap();
    let cut = decode_history_cursor(text(&thread["history"]["beforeCursor"]), &id).unwrap();
    assert_eq!(cut.before_seq, Some(window_start.seq));
    let pages = walk_history(host, &id, &thread["history"]["beforeCursor"], None).await;
    assert_eq!(activity_counts(&pages), [101]);
    assert_eq!(pluck(list(&pages[0]["turns"]), "/rewindable"), [false], "the compaction lies after the turn's prompt");
    indexed.finish().await;
}

/// "a cursor whose activity was rewritten since ends the block just past the one below it"
#[rt::test]
async fn a_cursor_whose_activity_was_rewritten_ends_just_past_the_one_below() {
    let indexed = indexed_host();
    let host = &indexed.host;
    let id = thread(host).await;
    seed_turn(host, "r-1", RUNNING).await;
    bulk_activities(host, Some("r-1"), 10, &id, 0).await;
    let r1 = indexed.index.turn_by_id(&id, "r-1").unwrap();
    let boundary = indexed.index.item_position(&id, "r-1-bulk-5").unwrap();
    let cut = cursor(&id, &r1.requested_at, "r-1", boundary.seq);
    // The same row, written again: its latest line moves on.
    bulk_activities(host, Some("r-1"), 1, &id, 5).await;
    assert_eq!(indexed.index.item_position_by_seq(&id, boundary.seq), None);
    let page = history(host, &id, before(&cut)).await;
    assert_eq!(activity_ids(&page["items"]), [0, 1, 2, 3, 4].map(|n| format!("r-1-bulk-{n}")));
    indexed.finish().await;
}

/// "an empty page when nothing is older"
#[rt::test]
async fn an_empty_page_when_nothing_is_older() {
    let indexed = indexed_host();
    let host = &indexed.host;
    let id = thread(host).await;
    seed_turn(host, "o-1", SETTLED).await;
    bulk_activities(host, Some("o-1"), 3, &id, 0).await;
    for turns in [None, Some(5)] {
        assert_eq!(
            history(host, &id, ThreadHistoryQuery { turns, ..Default::default() }).await,
            json!({
                "threadId": id, "turns": [], "items": [], "checkpoints": [], "page": { "beforeCursor": null }, "seq": log_length(host, &id),
            })
        );
    }
    indexed.finish().await;
}

/// Fifteen settled turns, each its prompt and three rows; the index caught up.
async fn fifteen_turns(host: &TestHost, index: Option<&Rc<dyn ThreadIndex>>) -> String {
    let id = thread(host).await;
    for n in 1..=15 {
        host.clock.advance(1_000);
        seed_turn(host, &format!("w-{n}"), SETTLED).await;
        bulk_activities(host, Some(&format!("w-{n}")), 3, &id, 0).await;
    }
    settle(host).await;
    if let Some(index) = index {
        index.drain().await;
    }
    id
}
fn windowed(agent_rows: Option<AgentRowsMode>) -> ThreadReadOptions {
    ThreadReadOptions { window: Some(ThreadReadWindow::Recent), agent_rows }
}
/// A bounded snapshot.
async fn recent(host: &TestHost, thread_id: &str) -> Value {
    rt::json::to_value(&*snapshot_with(host, thread_id, windowed(None)).await)
}
/// An item's identity.
fn row_key(item: &Value) -> String {
    format!("{}:{}", text(&item["kind"]), text(&item["id"]))
}
fn row_keys(items: &[Value]) -> Vec<String> {
    items.iter().map(row_key).collect()
}
/// The items of `full` that `window` does not hold.
fn dropped(full: &Value, window: &Value) -> Vec<Value> {
    let kept = unique(&row_keys(list(&window["items"])));
    list(&full["items"]).iter().filter(|item| !kept.contains(&row_key(item))).cloned().collect()
}

/// "a bounded snapshot leaves the settled turns before its latest to load older, and its cursor pages back exactly those rows"
#[rt::test]
async fn a_bounded_snapshot_leaves_the_older_turns_to_load() {
    let indexed = indexed_host();
    let host = &indexed.host;
    let id = fifteen_turns(host, Some(&indexed.index)).await;
    let full = snapshot(host, &id).await;
    let bounded = recent(host, &id).await;

    // The newest ten turns whole; everything but the window's rows is the snapshot's own.
    let rest = |thread: &Value| {
        let mut rest = thread.as_object().unwrap().clone();
        rest.shift_remove("items");
        rest.shift_remove("history");
        rest
    };
    assert_eq!(rest(&bounded), rest(&full), "turns, checkpoints, pending, roster, head and seq are untouched");
    let older = dropped(&full, &bounded);
    let row = |n: i64| {
        let rows = (0..3).map(move |row| format!("activity:w-{n}-bulk-{row}"));
        std::iter::once(format!("message:user:w-{n}")).chain(rows)
    };
    assert_eq!(row_keys(list(&bounded["items"])), (6..=15).flat_map(row).collect::<Vec<_>>());
    assert_eq!(row_keys(&older), (1..=5).flat_map(row).collect::<Vec<_>>());

    // The cursor names the line the kept window begins at: w-6's prompt.
    let w6 = indexed.index.turn_by_id(&id, "w-6").unwrap();
    let cut = cursor(&id, &w6.requested_at, "w-6", w6.first_seq);
    assert_eq!(
        bounded["history"],
        json!({ "indexed": true, "hasOlder": true, "beforeCursor": cut, "oldestRetainedOrdinal": 6, "totalTurns": 15, "windowCut": cut })
    );

    // Load older: exactly the dropped rows, as the full snapshot held them, each once, in order.
    let pages = walk_history(host, &id, &bounded["history"]["beforeCursor"], None).await;
    assert_eq!(pages[0]["page"]["endItemId"], "user:w-6", "the first page ends where the window begins");
    let paged: Vec<Value> = pages.iter().rev().flat_map(|page| list(&page["items"]).to_vec()).collect();
    assert_eq!(paged, older, "no gap, no duplicate, the same content");
    assert_eq!(pages.last().unwrap()["page"]["beforeCursor"], Value::Null);

    // The persisted fold is untouched: the next whole read is the same window.
    assert_eq!(snapshot(host, &id).await, full);
    indexed.finish().await;
}

/// "where the window's own boundary lies above the cut, its cursor stands, and its pages hold what the frame left out"
#[rt::test]
async fn where_the_windows_boundary_lies_above_the_cut_its_cursor_stands() {
    let indexed = indexed_host();
    let host = &indexed.host;
    let id = fifteen_turns(host, None).await;
    // The latest turn outgrows the parent window: the fold evicts every older turn's rows but their prompts, so history begins inside w-15.
    bulk_activities(host, Some("w-15"), ACTIVITY_RETENTION_LIMIT + ACTIVITY_RETENTION_SLACK, &id, 3).await;
    indexed.index.drain().await;
    let full = snapshot(host, &id).await;
    let bounded = recent(host, &id).await;
    assert_eq!(full["history"]["oldestRetainedOrdinal"], 15);
    assert_eq!(bounded["history"], full["history"], "the window's own bounds");
    let older = dropped(&full, &bounded);
    assert_eq!(row_keys(&older), [1, 2, 3, 4, 5].map(|n| format!("message:user:w-{n}")));
    let pages = walk_history(host, &id, &bounded["history"]["beforeCursor"], None).await;
    let paged: Vec<Value> = pages.iter().flat_map(|page| list(&page["items"]).to_vec()).collect();
    for item in &older {
        assert!(paged.contains(item), "{} is a page away", item["id"]);
    }
    indexed.finish().await;
}

/// "a page asked without a cursor but with the window's cut never ends below that cut, and without it is as ever"
#[rt::test]
async fn a_page_asked_with_the_windows_cut_never_ends_below_it() {
    let indexed = indexed_host();
    let host = &indexed.host;
    let id = fifteen_turns(host, Some(&indexed.index)).await;
    let full = snapshot(host, &id).await;
    let unbounded = history(host, &id, Default::default()).await;
    let bounded = recent(host, &id).await;
    let window_cut = text(&bounded["history"]["windowCut"]);
    let with_cut = |cut: &str| ThreadHistoryQuery { window_cut: Some(cut.to_owned()), ..Default::default() };
    // Any other cursorless request: the block below the whole window, as the host holds it, which, nothing evicted, is nothing at all.
    assert_eq!(history(host, &id, Default::default()).await, unbounded);
    assert_eq!(unbounded["items"], json!([]));
    // A client whose bounded window evicted a row asks without the snapshot's cursor, naming the cut: the page ends there, so every row that snapshot
    // left out is a page away.
    let first = history(host, &id, with_cut(window_cut)).await;
    assert_eq!(first["page"]["endItemId"], "user:w-6");
    assert_eq!(first, history(host, &id, before(window_cut)).await);
    // A cursor wins over the cut, and a cut that is not one of ours is none.
    assert_eq!(history(host, &id, with_cut("not a cursor")).await, unbounded);
    let mut held = unique(&row_keys(list(&bounded["items"])));
    held.extend(row_keys(list(&first["items"])));
    for page in walk_history(host, &id, &first["page"]["beforeCursor"], None).await {
        held.extend(row_keys(list(&page["items"])));
    }
    let lost: Vec<String> = row_keys(list(&full["items"])).into_iter().filter(|key| !held.contains(key)).collect();
    assert!(lost.is_empty(), "nothing is lost: {lost:?}");
    indexed.finish().await;
}

/// One row of a subagent (`agent_id`), or its anchor in the main timeline (none).
fn agent_row(
    host: &TestHost,
    thread_id: &str,
    row_id: &str,
    turn_id: Option<&str>,
    kind: &str,
    payload: Value,
    agent_id: Option<&str>,
) -> AppendableDomainEvent {
    let mut more = json!({ "payload": payload, "turnId": turn_id });
    if let Some(agent_id) = agent_id {
        more["agentId"] = json!(agent_id);
    }
    let row = activity(host, row_id, "tool", kind, kind, more);
    sink_event(host, thread_id, &format!("ingest-{row_id}"), "thread.activity-appended", json!({ "activity": row }))
}

/// "a bounded snapshot with on-demand agent rows: the trim first, then the settled agents' rows; their anchors stay in trimmed turns, and the frame
/// brings every row back"
#[rt::test]
async fn a_bounded_snapshot_with_on_demand_agent_rows() {
    let indexed = indexed_host();
    let host = &indexed.host;
    let id = thread(host).await;
    for n in 1..=15 {
        let turn_id = format!("w-{n}");
        host.clock.advance(1_000);
        seed_turn(host, &turn_id, SETTLED).await;
        bulk_activities(host, Some(&turn_id), 3, &id, 0).await;
        let Some(agent) = (match n {
            2 => Some("old-a"),
            14 => Some("new-b"),
            _ => None,
        }) else {
            continue;
        };
        let turn = Some(turn_id.as_str());
        let call = json!({ "toolUseId": format!("{agent}-1"), "title": "Bash" });
        let end = json!({ "taskId": agent, "agentKind": "agent", "status": "completed" });
        let rows = vec![
            agent_row(
                host,
                &id,
                &format!("{agent}-launch"),
                turn,
                "task.started",
                json!({ "taskId": agent, "agentKind": "agent", "title": agent }),
                None,
            ),
            agent_row(host, &id, &format!("{agent}-1-start"), turn, "tool.started", call.clone(), Some(agent)),
            agent_row(host, &id, &format!("{agent}-1-done"), turn, "tool.completed", call, Some(agent)),
            agent_row(host, &id, &format!("{agent}-end"), turn, "task.completed", end, None),
        ];
        host.orchestrator.ingestion_sink(&id, rows).await.unwrap();
    }
    settle(host).await;
    indexed.index.drain().await;
    let full = snapshot(host, &id).await;
    let bounded = recent(host, &id).await;
    let both = rt::json::to_value(&*snapshot_with(host, &id, windowed(Some(AgentRowsMode::OnDemand))).await);
    let (trimmed, lazy) = (ids(&bounded["items"]), ids(&both["items"]));
    let holds = |ids: &[String], id: &str| ids.iter().any(|each| each == id);
    assert!(trimmed.len() < list(&full["items"]).len(), "the trim cut older turns");
    assert!(!holds(&trimmed, "w-2-bulk-0"));
    // The trim keeps every agent's rows; the omission then takes the settled agents' own.
    for id in ["old-a-1-start", "old-a-1-done", "new-b-1-start"] {
        assert!(holds(&trimmed, id), "{id}: the trim keeps it");
        assert!(!holds(&lazy, id), "{id}: on demand");
    }
    for id in ["old-a-launch", "old-a-end", "new-b-launch", "new-b-end"] {
        assert!(holds(&lazy, id), "{id}: an anchor stays, in a trimmed turn too");
    }
    assert_eq!(both["omittedAgentIds"], json!(["new-b", "old-a"]));
    assert_eq!(both["history"], bounded["history"], "the trim's bounds, its window cut included");
    let mut anchors = trimmed;
    anchors.retain(|id| !id.ends_with("-1-start") && !id.ends_with("-1-done"));
    assert_eq!(lazy, anchors);
    // The frame: the agent's rows as the full window holds them.
    let frame = rt::json::to_value(&host.orchestrator.agent_rows_frame(&id, &["old-a".to_owned()]).unwrap());
    let own: Vec<Value> = list(&full["items"]).iter().filter(|item| item["agentId"] == "old-a").cloned().collect();
    assert_eq!(list(&frame["items"]), own);
    indexed.finish().await;
}

/// "a bounded read is the whole window without a usable index, or one that has not caught up"
#[rt::test]
async fn a_bounded_read_without_a_caught_up_index_is_the_whole_window() {
    let unindexed = test_host();
    let id = fifteen_turns(&unindexed, None).await;
    assert_eq!(recent(&unindexed, &id).await, snapshot(&unindexed, &id).await);
    stop(&unindexed).await;

    let indexed = indexed_host();
    let catching_up = OverriddenThreadIndex::new(indexed.index.clone());
    *catching_up.coverage.borrow_mut() = Some(Rc::new(|_, _| Promise::resolved(IndexCoverage::CatchingUp)));
    let behind = create_test_host(TestHostOptions { index: Some(catching_up), ..Default::default() });
    let id = fifteen_turns(&behind, Some(&indexed.index)).await;
    assert_eq!(recent(&behind, &id).await, snapshot(&behind, &id).await);
    stop(&behind).await;
    indexed.finish().await;
}

/// "a bounded read whose cut was judged by a failed index read is the whole window"
#[rt::test]
async fn a_bounded_read_judged_by_a_failed_index_read_is_the_whole_window() {
    let indexed = indexed_host();
    let failing = OverriddenThreadIndex::new(indexed.index.clone());
    let failures = Rc::new(Cell::new(0));
    let (index, counted) = (indexed.index.clone(), failures.clone());
    *failing.read_failures.borrow_mut() = Some(Rc::new(move || index.read_failures() + counted.get()));
    // What a failed read answers: counted, and as if nothing was ever reverted.
    let counted = failures.clone();
    *failing.latest_revert_seq.borrow_mut() = Some(Rc::new(move |_| {
        counted.set(counted.get() + 1);
        0
    }));
    let host = create_test_host(TestHostOptions { index: Some(failing), ..Default::default() });
    let id = fifteen_turns(&host, Some(&indexed.index)).await;
    let bounded = recent(&host, &id).await;
    assert_eq!(failures.get(), 1, "the cut was judged by the failed read");
    assert_eq!(bounded, snapshot(&host, &id).await);
    assert_eq!(bounded["history"]["indexed"], json!(true));
    stop(&host).await;
    indexed.finish().await;
}

/// "searches through the index, and answers `indexed: false` without one"
#[rt::test]
async fn searches_through_the_index() {
    let none = test_host();
    assert_eq!(search(&none, "hello", 5, None), json!({ "query": "hello", "hits": [], "truncated": false, "indexed": false }));
    stop(&none).await;
    let indexed = indexed_host();
    let host = &indexed.host;
    let id = thread(host).await;
    turn(host, &id, "hello first").await;
    turn(host, &id, "hello second").await;
    indexed.index.drain().await;
    let found = search(host, "hello", 1, Some("/work/project"));
    assert_eq!(found["indexed"], true);
    assert_eq!(found["truncated"], true);
    assert_eq!(list(&found["hits"]).len(), 1);
    assert_eq!(found["hits"][0]["threadId"], id);
    assert_eq!(found["hits"][0]["role"], "user");
    assert_eq!(search(host, "hello", 5, Some("/work/other"))["hits"], json!([]));
    assert_eq!(search(host, "   ", 2, None)["hits"], json!([]));
    indexed.finish().await;
}

// attachment delivery
//
// Real files, because the turn effect stats every attachment before it sends. The fake store maps an id straight to its `source_path`, so
// `<dir>/<name>` is also the path `resolve_attachment` answers (and a message-mode echo names).

/// A file of that many bytes in `dir`; its path.
fn file_of(dir: &TempDir, name: &str, size: usize) -> String {
    dir.write(name, "a".repeat(size))
}

/// "hands the adapter every attachment with the size the host STAT'd, and the text as typed"
#[rt::test]
async fn hands_the_adapter_every_attachment_with_the_statd_size() {
    let dir = temp_dir("agent-host-lines-");
    let host = test_host();
    let id = thread(&host).await;
    let shot = put_attachment(&host, "shot.png", Some("image/png"), &file_of(&dir, "shot.png", 5)).await;
    let report = put_attachment(&host, "report.pdf", Some("application/pdf"), &file_of(&dir, "report.pdf", 12)).await;
    // The client DECLARES a size; the host stats the file, and that size wins.
    let image = |size: i64| json!({ "type": "image", "id": shot["id"], "name": "shot.png", "mimeType": "image/png", "sizeBytes": size });
    send(&host, &id, "turn", json!({ "input": "summarise", "attachments": [image(999), report] })).await;
    settle(&host).await;

    // The host adds nothing to the text: an adapter names whatever it does not ingest natively in its own `Attached files:` block.
    let sent = last_turn(&host.adapter);
    assert_eq!(sent["input"], "summarise");
    assert_eq!(
        sent["attachments"],
        json!([
            image(5),
            { "type": "file", "id": report["id"], "name": "report.pdf", "mimeType": "application/pdf", "sizeBytes": 12 },
        ])
    );
    assert_eq!(messages(&host, &id).last().unwrap()["payload"]["text"], "summarise");
    stop(&host).await;
}

/// "a steer resolves and stats its files too"
#[rt::test]
async fn a_steer_resolves_and_stats_its_files_too() {
    let dir = temp_dir("agent-host-lines-");
    let host = test_host();
    let id = thread(&host).await;
    turn(&host, &id, "first").await;
    let notes = put_attachment(&host, "notes.md", None, &file_of(&dir, "notes.md", 4)).await;
    send(&host, &id, "turn", json!({ "input": "steer", "attachments": [notes] })).await;
    settle(&host).await;
    let turns = details(&host.adapter, SendTurn);
    assert_eq!(turns.len(), 2);
    assert_eq!(turns[1]["input"], "steer");
    assert_eq!(turns[1]["attachments"][0]["sizeBytes"], 4);
    assert_eq!(events(&host, &id, "thread.turn-start-requested").len(), 1, "still a steer, not a second turn");
    stop(&host).await;
}

/// "a message-mode answer's steer carries its files, and its text already names them"
#[rt::test]
async fn a_message_mode_answers_steer_carries_its_files() {
    let dir = temp_dir("agent-host-lines-");
    let path = file_of(&dir, "notes.md", 4);
    let host = test_host();
    let id = thread(&host).await;
    turn(&host, &id, "go").await;
    open_question(&host, "codex-async:t:2", true, None, &id).await;
    settle(&host).await;
    let notes = put_attachment(&host, "notes.md", None, &path).await;
    let answer = json!({
        "requestId": "codex-async:t:2", "answers": { "Which branch?": "main" }, "attachmentsByQuestionId": { "Which branch?": [notes] },
    });
    send(&host, &id, "answer", answer).await;
    settle(&host).await;
    let echo = format!("Which branch?\nmain\nAttached file: notes.md ({path})");
    let sent = last_turn(&host.adapter);
    assert_eq!(sent["input"], echo);
    assert_eq!(sent["attachments"][0]["sizeBytes"], 4);
    let answered = messages(&host, &id).into_iter().find(|event| event["payload"]["messageId"] == "async-answer:codex-async:t:2");
    assert_eq!(answered.unwrap()["payload"]["text"], echo);
    stop(&host).await;
}

fn ghost() -> Value {
    json!({ "type": "file", "id": "thread-1-404", "name": "ghost.md", "sizeBytes": 1 })
}

/// "an answer naming a file the host no longer has is refused, and the card stays open"
#[rt::test]
async fn an_answer_naming_a_missing_file_is_refused() {
    let host = test_host();
    let id = thread(&host).await;
    send(&host, &id, "turn", json!({ "input": "go" })).await;
    open_question(&host, "q-ghost", false, None, &id).await;
    open_question(&host, "codex-async:t:9", true, None, &id).await;
    settle(&host).await;
    let logged = log_length(&host, &id);
    for request_id in ["q-ghost", "codex-async:t:9"] {
        let answer = json!({
            "requestId": request_id, "answers": { "Which branch?": "main" }, "attachmentsByQuestionId": { "Which branch?": [ghost()] },
        });
        refused(command(&host, &id, "answer", answer).await, "INVALID_COMMAND");
    }
    settle(&host).await;
    assert_eq!(log_length(&host, &id), logged, "nothing was committed");
    assert_eq!(count_calls(&host.adapter, RespondToUserInput), 0);
    let open = pluck(list(&summary(&host, &id)["pendingRequests"]), "/requestId");
    assert_eq!(open, ["q-ghost", "codex-async:t:9"], "both cards are still open");
    stop(&host).await;
}

/// "a turn naming an attachment the host does not have is refused as a row, and nothing is sent"
#[rt::test]
async fn a_turn_naming_a_missing_attachment_is_refused_as_a_row() {
    let host = test_host();
    let id = thread(&host).await;
    send(&host, &id, "turn", json!({ "input": "read this", "attachments": [ghost()] })).await;
    settle(&host).await;
    assert_eq!(sends(&host), 0);
    assert_eq!(rows(&host, &id, "provider.turn.start.failed").len(), 1);
    stop(&host).await;
}

// the box turn-start hook

/// "is told of every live turn start with the thread's launch, never of a replayed one"
#[rt::test]
async fn the_turn_start_hook_is_told_of_every_live_turn() {
    let started: Rc<RefCell<Vec<TurnStartedInput>>> = Rc::default();
    let into = started.clone();
    let hook = Rc::new(move |input| {
        into.borrow_mut().push(input);
        Ok(())
    });
    let host = create_test_host(TestHostOptions { on_turn_started: Some(hook), ..Default::default() });
    let id = thread(&host).await;
    turn(&host, &id, "go").await;
    let turn_id = turn_id(&host.adapter, 0);

    let consumed = host.orchestrator.consume(host.adapter.clone());
    let raw = json!({ "source": HISTORICAL_RAW_SOURCE, "method": "history", "payload": {} });
    emit(&host, &id, "turn.started", json!({ "turnId": "replayed-turn", "raw": raw }));
    turn_boundary(&host, "turn.started", &turn_id);
    turn_boundary(&host, "turn.completed", &turn_id);
    until(|| turn_end_requests(&host).iter().any(|(ended, _)| *ended == Some(turn_id.clone()))).await;
    settle(&host).await;
    assert_eq!(started.borrow().iter().map(|input| input.thread_id.clone()).collect::<Vec<_>>(), [id.clone()]);
    assert_eq!(started.borrow()[0].launch, host.orchestrator.launch_config(&id));
    finish(&host, consumed).await;
}

/// "a failing turn-start hook does not stop turn completion"
#[rt::test]
async fn a_failing_turn_start_hook_does_not_stop_turn_completion() {
    let hook = Rc::new(|_| Err(Error::new("hook broke")));
    let host = create_test_host(TestHostOptions { on_turn_started: Some(hook), ..Default::default() });
    use_ingestion(&host, ingestion_options(&host));
    let id = thread(&host).await;
    turn(&host, &id, "go").await;
    let turn_id = turn_id(&host.adapter, 0);
    let consumed = host.orchestrator.consume(host.adapter.clone());
    turn_boundary(&host, "turn.started", &turn_id);
    turn_boundary(&host, "turn.completed", &turn_id);
    host.adapter.close();
    consumed.await;
    settle(&host).await;
    assert_eq!(list(&snapshot(&host, &id).await["turns"]).last().unwrap()["state"], "completed");
    stop(&host).await;
}

// a message over pending approvals redirects the agent

fn redirect(input: &str, decline_approvals: Value) -> Value {
    json!({ "input": input, "declineApprovals": decline_approvals })
}
/// The decisions the log recorded: request and decision.
fn decisions(host: &TestHost, thread_id: &str) -> Vec<Value> {
    pluck(&events(host, thread_id, "thread.approval-response-requested"), "/payload")
}

/// "declines every approval the user saw, with the redirect flag, THEN steers the message — once per command"
#[rt::test]
async fn declines_every_approval_the_user_saw_then_steers() {
    let host = test_host();
    let id = thread(&host).await;
    send(&host, &id, "turn", json!({ "input": "go" })).await;
    open_approval(&host, "req-1", &id).await;
    open_approval(&host, "req-2", &id).await;
    settle(&host).await;

    let mut body = redirect("use the staging bucket instead", json!(["req-2", "req-1"]));
    body["commandId"] = json!(cmd());
    send(&host, &id, "turn", body.clone()).await;
    settle(&host).await;
    // A retry under the same id is the receipt's: nothing is declined or sent again.
    send(&host, &id, "turn", body.clone()).await;
    settle(&host).await;

    let mut order = kinds(&host.adapter);
    order.retain(|kind| matches!(kind, RespondToApproval | SendTurn));
    assert_eq!(order, [SendTurn, RespondToApproval, RespondToApproval, SendTurn], "both declines reach the provider before the steer");
    assert_eq!(
        details(&host.adapter, RespondToApproval),
        [
            json!({ "requestId": "req-1", "decision": "decline", "redirect": true }),
            json!({ "requestId": "req-2", "decision": "decline", "redirect": true }),
        ]
    );
    assert_eq!(last_turn(&host.adapter)["input"], "use the staging bucket instead");
    let responses = events(&host, &id, "thread.approval-response-requested");
    let named: Vec<_> =
        responses.iter().map(|event| [&event["commandId"], &event["payload"]["requestId"], &event["payload"]["decision"]]).collect();
    let (command_id, decline) = (&body["commandId"], &json!("decline"));
    assert_eq!(named, [[command_id, &json!("req-1"), decline], [command_id, &json!("req-2"), decline]]);
    assert_eq!(events(&host, &id, "thread.turn-start-requested").len(), 1, "the redirect steers the running turn");
    stop(&host).await;
}

/// "an approval the user never saw refuses the whole send: nothing is declined, nothing is sent"
#[rt::test]
async fn an_approval_the_user_never_saw_refuses_the_whole_send() {
    let host = test_host();
    let id = thread(&host).await;
    send(&host, &id, "turn", json!({ "input": "go" })).await;
    open_approval(&host, "req-1", &id).await;
    open_approval(&host, "req-new", &id).await;
    settle(&host).await;
    let (sent, logged) = (sends(&host), log_length(&host, &id));
    let refusal = refused(command(&host, &id, "turn", redirect("stop that", json!(["req-1"]))).await, "COMMAND_REJECTED");
    assert_eq!(refusal.message, APPROVAL_ARRIVED_REASON);
    settle(&host).await;
    assert_eq!(count_calls(&host.adapter, RespondToApproval), 0);
    assert_eq!(sends(&host), sent);
    assert_eq!(log_length(&host, &id), logged, "nothing written");
    assert_eq!(summary(&host, &id)["hasPendingApprovals"], true);
    stop(&host).await;
}

/// "an approval answered meanwhile is skipped, and the message still goes out"
#[rt::test]
async fn an_approval_answered_meanwhile_is_skipped() {
    let host = test_host();
    let id = thread(&host).await;
    send(&host, &id, "turn", json!({ "input": "go" })).await;
    open_approval(&host, "req-1", &id).await;
    settle(&host).await;
    adapter_resolution(&host, "req-1", Card::Approval, json!({ "decision": "accept", "requestKind": "command" }), &id).await;
    settle(&host).await;
    send(&host, &id, "turn", redirect("and then tidy up", json!(["req-1"]))).await;
    settle(&host).await;
    assert_eq!(count_calls(&host.adapter, RespondToApproval), 0);
    assert_eq!(last_turn(&host.adapter)["input"], "and then tidy up");
    stop(&host).await;
}

/// "refuses a /compact redirect and a malformed list before anything is written"
#[rt::test]
async fn refuses_a_compact_redirect_and_a_malformed_list() {
    let host = test_host();
    let id = thread(&host).await;
    send(&host, &id, "turn", json!({ "input": "go" })).await;
    open_approval(&host, "req-1", &id).await;
    settle(&host).await;
    let refusal = refused(command(&host, &id, "turn", redirect("/compact", json!(["req-1"]))).await, "COMMAND_REJECTED");
    assert_eq!(refusal.message, REDIRECT_COMPACT_REASON);
    for malformed in [json!("req-1"), json!([""]), json!([1]), json!({})] {
        refused(command(&host, &id, "turn", redirect("hi", malformed)).await, "INVALID_COMMAND");
    }
    settle(&host).await;
    assert_eq!(count_calls(&host.adapter, RespondToApproval), 0);
    stop(&host).await;
}

// an approval is answered once, whoever answers first

fn decide(request_id: &str, decision: &str) -> Value {
    json!({ "commandId": cmd(), "requestId": request_id, "decision": decision })
}

/// "a redirect racing another answer skips the answered approval and declines only the rest"
#[rt::test]
async fn a_redirect_racing_another_answer_declines_only_the_rest() {
    let host = test_host();
    let id = thread(&host).await;
    send(&host, &id, "turn", json!({ "input": "go" })).await;
    open_approval(&host, "req-1", &id).await;
    open_approval(&host, "req-2", &id).await;
    settle(&host).await;
    // Another tab approves req-1; the provider's resolution has not been ingested yet.
    send(&host, &id, "approval", decide("req-1", "accept")).await;
    settle(&host).await;
    assert_eq!(summary(&host, &id)["hasPendingApprovals"], true, "req-1 is still pending");

    send(&host, &id, "turn", redirect("do it differently", json!(["req-1", "req-2"]))).await;
    settle(&host).await;
    assert_eq!(
        details(&host.adapter, RespondToApproval),
        [
            json!({ "requestId": "req-1", "decision": "accept" }),
            json!({ "requestId": "req-2", "decision": "decline", "redirect": true }),
        ],
        "req-1 is answered once, with the user's Approve"
    );
    assert_eq!(
        decisions(&host, &id),
        [json!({ "requestId": "req-1", "decision": "accept" }), json!({ "requestId": "req-2", "decision": "decline" })]
    );
    assert!(rows(&host, &id, "provider.approval.respond.failed").is_empty());
    stop(&host).await;
}

/// "an answered approval the redirect does not list is no reason to refuse it"
#[rt::test]
async fn an_answered_approval_the_redirect_does_not_list_is_no_refusal() {
    let host = test_host();
    let id = thread(&host).await;
    send(&host, &id, "turn", json!({ "input": "go" })).await;
    open_approval(&host, "req-1", &id).await;
    open_approval(&host, "req-2", &id).await;
    settle(&host).await;
    // req-2 arrived and was approved over MCP after the user looked.
    send(&host, &id, "approval", decide("req-2", "accept")).await;
    settle(&host).await;
    send(&host, &id, "turn", redirect("stop that", json!(["req-1"]))).await;
    settle(&host).await;
    assert_eq!(
        details(&host.adapter, RespondToApproval),
        [
            json!({ "requestId": "req-2", "decision": "accept" }),
            json!({ "requestId": "req-1", "decision": "decline", "redirect": true }),
        ]
    );
    stop(&host).await;
}

/// "a second answer to an answered approval is refused; a failed answer can be given again"
#[rt::test]
async fn a_second_answer_to_an_answered_approval_is_refused() {
    let host = test_host();
    let id = thread(&host).await;
    send(&host, &id, "turn", json!({ "input": "go" })).await;
    open_approval(&host, "req-1", &id).await;
    settle(&host).await;
    let first = decide("req-1", "accept");
    send(&host, &id, "approval", first.clone()).await;
    settle(&host).await;
    // The same command again is its receipt's, not a refusal.
    send(&host, &id, "approval", first).await;
    let refusal = refused(command(&host, &id, "approval", decide("req-1", "decline")).await, "COMMAND_REJECTED");
    assert_eq!(refusal.message, APPROVAL_ALREADY_ANSWERED_REASON);
    settle(&host).await;
    assert_eq!(count_calls(&host.adapter, RespondToApproval), 1);

    // The provider's resolution lands: the id is free for a new request.
    adapter_resolution(&host, "req-1", Card::Approval, json!({ "decision": "accept", "requestKind": "command" }), &id).await;
    open_approval(&host, "req-2", &id).await;
    settle(&host).await;
    host.adapter.fail_next(ScriptedFailure::Approval, Error::new("transport closed"));
    send(&host, &id, "approval", decide("req-2", "accept")).await;
    settle(&host).await;
    // The answer failed (not a stale request): the card is open to answer again.
    send(&host, &id, "approval", decide("req-2", "accept")).await;
    settle(&host).await;
    let answers = details(&host.adapter, RespondToApproval);
    assert_eq!(answers.iter().filter(|answer| answer["requestId"] == "req-2").count(), 2);
    stop(&host).await;
}

/// "the answer survives a restart: a new host rebuilds it from the log"
#[rt::test]
async fn an_approvals_answer_survives_a_restart() {
    let first = test_host();
    let id = thread(&first).await;
    send(&first, &id, "turn", json!({ "input": "go" })).await;
    open_approval(&first, "req-1", &id).await;
    settle(&first).await;
    send(&first, &id, "approval", decide("req-1", "accept")).await;
    settle(&first).await;
    stop(&first).await;

    let next = on_store(&first.store);
    read(&next, &id, None).await;
    let refusal = refused(command(&next, &id, "approval", decide("req-1", "decline")).await, "COMMAND_REJECTED");
    assert_eq!(refusal.message, APPROVAL_ALREADY_ANSWERED_REASON);
    stop(&next).await;
}

// a question is answered once, whoever answers first

fn answer(request_id: &str, choice: &str) -> Value {
    json!({ "commandId": cmd(), "requestId": request_id, "answers": { "Which branch?": choice } })
}

/// "a second answer while the first is on its way is refused; its retry is the receipt's"
#[rt::test]
async fn a_second_answer_to_a_question_is_refused() {
    let host = test_host();
    let id = thread(&host).await;
    send(&host, &id, "turn", json!({ "input": "go" })).await;
    open_question(&host, "q-1", false, None, &id).await;
    settle(&host).await;
    let first = answer("q-1", "main");
    send(&host, &id, "answer", first.clone()).await;
    settle(&host).await;
    send(&host, &id, "answer", first).await;
    let refusal = refused(command(&host, &id, "answer", answer("q-1", "develop")).await, "COMMAND_REJECTED");
    assert_eq!(refusal.message, QUESTION_ALREADY_ANSWERED_REASON);
    settle(&host).await;
    assert_eq!(details(&host.adapter, RespondToUserInput), [json!({ "requestId": "q-1", "answers": { "Which branch?": "main" } })]);

    // The provider's resolution lands; a new question under the same id takes an answer again.
    adapter_resolution(&host, "q-1", Card::Question, json!({ "answers": { "Which branch?": "main" } }), &id).await;
    open_question(&host, "q-1", false, None, &id).await;
    settle(&host).await;
    send(&host, &id, "answer", answer("q-1", "develop")).await;
    settle(&host).await;
    assert_eq!(count_calls(&host.adapter, RespondToUserInput), 2);
    stop(&host).await;
}

/// "the answer survives a restart: a new host rebuilds it from the log"
#[rt::test]
async fn a_questions_answer_survives_a_restart() {
    let first = test_host();
    let id = thread(&first).await;
    send(&first, &id, "turn", json!({ "input": "go" })).await;
    open_question(&first, "q-1", false, None, &id).await;
    settle(&first).await;
    send(&first, &id, "answer", answer("q-1", "main")).await;
    settle(&first).await;
    stop(&first).await;

    let next = on_store(&first.store);
    let thread = snapshot(&next, &id).await;
    assert_eq!(pluck(list(&thread["answeredQuestions"]), "/0"), ["q-1"], "the snapshot tells clients");
    let refusal = refused(command(&next, &id, "answer", answer("q-1", "develop")).await, "COMMAND_REJECTED");
    assert_eq!(refusal.message, QUESTION_ALREADY_ANSWERED_REASON);
    stop(&next).await;
}

// a message over a subagent's approval goes to that subagent

async fn open_subagent_approval(host: &TestHost, request_id: &str, agent_id: Option<&str>) {
    let mut payload = json!({ "requestId": request_id, "requestKind": "command" });
    if let Some(agent_id) = agent_id {
        payload["requestingAgentId"] = json!(agent_id);
    }
    let more = json!({ "payload": payload });
    let row = activity(host, &format!("approval:{request_id}"), "approval", "approval.requested", "Run a command?", more);
    push_activity(host, "thread-1", row).await;
}
fn feedback_host(supports: Option<bool>) -> TestHost {
    claude_that(AdapterCapabilities {
        approval_feedback_to_subagents: supports,
        ..scripted_adapter::default_scripted_capabilities()
    })
}

/// "only a subagent's approval: it is declined WITH the user's words, and nothing is steered"
#[rt::test]
async fn a_subagents_approval_is_declined_with_the_users_words() {
    let host = feedback_host(Some(true));
    let id = thread(&host).await;
    send(&host, &id, "turn", json!({ "input": "go" })).await;
    open_subagent_approval(&host, "req-sub", Some("task-1")).await;
    settle(&host).await;
    let sent = sends(&host);
    let turns = events(&host, &id, "thread.turn-start-requested").len();

    let mut with_file = redirect("use the fixtures dir", json!(["req-sub"]));
    with_file["attachments"] = json!([{ "type": "file", "id": "f1", "name": "a.txt", "sizeBytes": 1 }]);
    let refusal = refused(command(&host, &id, "turn", with_file).await, "COMMAND_REJECTED");
    assert_eq!(refusal.message, SUBAGENT_FEEDBACK_ATTACHMENTS_REASON);
    send(&host, &id, "turn", redirect("use the fixtures dir", json!(["req-sub"]))).await;
    settle(&host).await;

    assert_eq!(
        details(&host.adapter, RespondToApproval),
        [json!({ "requestId": "req-sub", "decision": "decline", "redirect": true, "feedback": "use the fixtures dir" })]
    );
    assert_eq!(sends(&host), sent, "no steer");
    assert_eq!(events(&host, &id, "thread.turn-start-requested").len(), turns);
    let recorded = messages(&host, &id).last().unwrap()["payload"].clone();
    assert_eq!(recorded["text"], "use the fixtures dir", "the user's words stay in the thread");
    assert_eq!(recorded["role"], "user");
    assert_eq!(recorded.get("interactionMode"), None);
    stop(&host).await;
}

/// "with a main-agent approval among them: the subagent gets the words, the main agent the redirect and the steer"
#[rt::test]
async fn a_main_agent_approval_among_them_is_redirected_and_steered() {
    let host = feedback_host(Some(true));
    let id = thread(&host).await;
    send(&host, &id, "turn", json!({ "input": "go" })).await;
    open_subagent_approval(&host, "req-main", None).await;
    open_subagent_approval(&host, "req-sub", Some("task-1")).await;
    settle(&host).await;
    send(&host, &id, "turn", redirect("stop and summarise", json!(["req-main", "req-sub"]))).await;
    settle(&host).await;
    assert_eq!(
        details(&host.adapter, RespondToApproval),
        [
            json!({ "requestId": "req-main", "decision": "decline", "redirect": true }),
            json!({ "requestId": "req-sub", "decision": "decline", "redirect": true, "feedback": "stop and summarise" }),
        ]
    );
    assert_eq!(last_turn(&host.adapter)["input"], "stop and summarise", "the main agent is steered");
    stop(&host).await;
}

/// "an adapter that cannot hand a denial's text over keeps the redirect and the steer"
#[rt::test]
async fn an_adapter_without_denial_text_keeps_the_redirect_and_the_steer() {
    let host = feedback_host(None);
    let id = thread(&host).await;
    send(&host, &id, "turn", json!({ "input": "go" })).await;
    open_subagent_approval(&host, "req-sub", Some("child-1")).await;
    settle(&host).await;
    send(&host, &id, "turn", redirect("do it later", json!(["req-sub"]))).await;
    settle(&host).await;
    assert_eq!(details(&host.adapter, RespondToApproval), [json!({ "requestId": "req-sub", "decision": "decline", "redirect": true })]);
    assert_eq!(last_turn(&host.adapter)["input"], "do it later");
    stop(&host).await;
}

// on-demand agent rows

const ON_DEMAND: ThreadReadOptions = ThreadReadOptions { window: None, agent_rows: Some(AgentRowsMode::OnDemand) };

/// A settled agent `a` (a big call), a running agent `b`, as an adapter's ingested rows.
async fn fleet(host: &TestHost) -> String {
    let id = thread(host).await;
    let rows = vec![
        agent_row(host, &id, "a-launch", None, "task.started", json!({ "taskId": "a", "agentKind": "agent" }), None),
        agent_row(host, &id, "b-launch", None, "task.started", json!({ "taskId": "b", "agentKind": "agent" }), None),
        // Persisted whole, slimmed on the way to the wire.
        agent_row(host, &id, "a1-done", None, "tool.completed", json!({ "toolUseId": "a1", "output": "x".repeat(200_000) }), Some("a")),
        agent_row(host, &id, "b1-start", None, "tool.started", json!({ "toolUseId": "b1" }), Some("b")),
        agent_row(host, &id, "a-end", None, "task.completed", json!({ "taskId": "a", "agentKind": "agent", "status": "completed" }), None),
    ];
    host.orchestrator.ingestion_sink(&id, rows).await.unwrap();
    settle(host).await;
    id
}
/// A read's answer, as it goes on the wire.
async fn wire(host: &TestHost, thread_id: &str, options: ThreadReadOptions) -> String {
    rt::json::stringify(&host.orchestrator.read_thread(thread_id, None, options).await.unwrap())
}

/// "leaves the settled agent's rows out of an opted-in snapshot only, after slimming"
#[rt::test]
async fn leaves_the_settled_agents_rows_out_of_an_opted_in_snapshot_only() {
    let host = test_host();
    let id = fleet(&host).await;
    let whole = wire(&host, &id, Default::default()).await;
    assert_eq!(wire(&host, &id, Default::default()).await, whole, "no opt-in: the snapshot as it always was");
    let full = snapshot(&host, &id).await;
    let lazy = rt::json::to_value(&*snapshot_with(&host, &id, ON_DEMAND).await);
    assert!(list(&lazy["omittedAgentIds"]).contains(&json!("a")));
    let kept = ids(&lazy["items"]);
    let holds = |id: &str| kept.iter().any(|each| each == id);
    assert!(!holds("a1-done"));
    assert!(holds("a-launch") && holds("a-end"));
    // The frame carries the row exactly as the full snapshot does: slimmed.
    let frame = rt::json::to_value(&host.orchestrator.agent_rows_frame(&id, &["a".to_owned()]).unwrap());
    assert_eq!(frame["seq"], full["seq"]);
    let own: Vec<Value> = list(&full["items"]).iter().filter(|item| item["id"] == "a1-done").cloned().collect();
    assert_eq!(list(&frame["items"]), own);
    assert!(rt::json::stringify(&frame["items"]).len() < 100_000, "slimmed like the snapshot");
    // The fold itself is untouched.
    assert_eq!(wire(&host, &id, Default::default()).await, whole);
    stop(&host).await;
}

/// "a replay is never touched by the opt-in, and a thread it has not loaded has no frame"
#[rt::test]
async fn a_replay_is_never_touched_by_the_opt_in() {
    let host = test_host();
    let id = fleet(&host).await;
    let replay = rt::json::to_value(&host.orchestrator.read_thread(&id, Some(1), ON_DEMAND).await.unwrap());
    assert_eq!(replay["kind"], "events");
    assert_eq!(replay, read(&host, &id, Some(1)).await);
    assert!(host.orchestrator.agent_rows_frame("never-loaded", &["a".to_owned()]).is_none());
    stop(&host).await;
}

/// "takes messages again once ${file} can be read"
#[rt::test]
async fn takes_messages_again_once_a_file_can_be_read() {
    for file in ["events.ndjson", "meta.json"] {
        let root = temp_dir("orq-unreadable-");
        let open = || create_thread_store(ThreadStoreOptions { root_dir: root.path().to_owned(), ..Default::default() });
        let first_store = open();
        let first = create_test_host_on(first_store.clone(), TestHostOptions::default());
        let id = first.create_thread(TestThreadInput::default()).await.unwrap();
        first.settle().await.unwrap();
        first.stop().await.unwrap();
        first_store.close();
        let meta_path = format!("{}/threads/{id}/meta.json", root.path());
        let mut meta: Value = serde_json::from_str(&sync::read_file_to_string(&meta_path).unwrap()).unwrap();
        meta["forkStrategy"] = json!("native");
        sync::write_file(&meta_path, meta.to_string()).unwrap();

        // A directory in the file's place: every read of it fails, whoever runs the test.
        let file_path = format!("{}/threads/{id}/{file}", root.path());
        let aside = format!("{file_path}.aside");
        sync::rename(&file_path, &aside).unwrap();
        sync::mkdir(&file_path, Default::default()).unwrap();
        let store = open();
        let next = create_test_host_on(store.clone(), TestHostOptions::default());
        let say = |input: &str| next.orchestrator.command(&id, orq_api_agent_chat_13::api_pkg::agent_chat::AgentChatCommandName::Turn, json!({ "commandId": cmd(), "input": input }));
        say("too early").await.unwrap_err();
        sync::rmdir(&file_path).unwrap();
        sync::rename(&aside, &file_path).unwrap();

        say("hello again").await.unwrap();
        next.settle().await.unwrap();
        assert_eq!(last_turn(&next.adapter)["input"], "hello again", "{file}");
        assert_eq!(store.thread_error(&id), None, "{file}");
        let head = store.load_head(&id, Default::default()).await.unwrap().unwrap();
        assert_eq!(rt::json::to_value(&head)["forkStrategy"], "native", "what only meta.json holds is kept");
        next.stop().await.unwrap();
        store.close();
    }
}

/// "resumes from the binding once binding.json can be read"
#[rt::test]
async fn resumes_from_the_binding_once_it_can_be_read() {
    let root = temp_dir("orq-unreadable-");
    let open = || create_thread_store(ThreadStoreOptions { root_dir: root.path().to_owned(), ..Default::default() });
    let first_store = open();
    let first = create_test_host_on(first_store.clone(), TestHostOptions::default());
    let id = first.create_thread(TestThreadInput::default()).await.unwrap();
    let patch = ProviderSessionBindingPatch { resume_cursor: Some(json!({ "cursor": "stored" })), ..Default::default() };
    first_store.upsert_session_binding(UpsertSessionBindingInput { thread_id: id.clone(), adapter: AgentAdapterId::Claude, patch }).await.unwrap();
    first.stop().await.unwrap();
    first_store.close();

    let file_path = format!("{}/threads/{id}/binding.json", root.path());
    let aside = format!("{file_path}.aside");
    sync::rename(&file_path, &aside).unwrap();
    sync::mkdir(&file_path, Default::default()).unwrap();
    let store = open();
    let next = create_test_host_on(store.clone(), TestHostOptions::default());
    next.orchestrator.read_thread(&id, None, Default::default()).await.unwrap();
    sync::rmdir(&file_path).unwrap();
    sync::rename(&aside, &file_path).unwrap();

    let turn = orq_api_agent_chat_13::api_pkg::agent_chat::AgentChatCommandName::Turn;
    next.orchestrator.command(&id, turn, json!({ "commandId": cmd(), "input": "go on" })).await.unwrap();
    next.settle().await.unwrap();
    assert_eq!(last_start(&next.adapter)["resumeCursor"], json!({ "cursor": "stored" }));
    next.stop().await.unwrap();
    store.close();
}
