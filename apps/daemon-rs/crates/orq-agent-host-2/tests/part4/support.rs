//! What the tests of this group share. Events, rows, calls and heads are read as the JSON they are on the wire, so an assertion names what the TS
//! test names.
use orq_agent_host_1::agent_host::services::AppendableDomainEvent;
pub use orq_agent_host_2::agent_host::orchestration::testing::*;
use orq_agent_host_ingestion_2::agent_host::ingestion::{IngestionOptions, IngestionSink, create_ingestion};
use orq_agent_host_orchestration_1::agent_host::orchestration::errors::AgentChatCommandError;
use orq_agent_host_orchestration_2::agent_host::orchestration::liveness::{LivenessRegistryOptions, create_liveness_registry};
use orq_agent_host_orchestration_4::agent_host::orchestration::orchestrator::ThreadReadOptions;
pub use orq_api_agent_chat_13::api_pkg::agent_chat::AgentAdapterId;
use orq_api_agent_chat_13::api_pkg::agent_chat::{AgentChatCommandName, CommandReceiptResponse, RuntimeEvent, ThreadReadResponse, ThreadSnapshotPayload};
use rt::{Promise, Result};
pub use serde_json::{Value, json};
use std::cell::Cell;
use std::rc::Rc;

thread_local!(static SEQ: Cell<i64> = const { Cell::new(0) });
/// The next number of this test's one counter.
pub fn next() -> i64 {
    SEQ.set(SEQ.get() + 1);
    SEQ.get()
}
/// A fresh command id.
pub fn cmd() -> String {
    format!("cmd-{}", next())
}

/// `new Promise((resolve) => setImmediate(resolve))`: everything ready runs first. It moves no clock.
pub async fn immediate() {
    rt::promise::after_microtasks(200).await;
}

// Hosts

/// `createTestHost()`.
pub fn test_host() -> TestHost {
    create_test_host(TestHostOptions::default())
}
/// `createScriptedAdapter({ id })`.
pub fn scripted(id: AgentAdapterId) -> Rc<ScriptedAdapter> {
    create_scripted_adapter(ScriptedAdapterOptions { id: Some(id), ..Default::default() })
}
/// The options of a host with that one adapter.
pub fn with_adapter(adapter: &Rc<ScriptedAdapter>) -> TestHostOptions {
    use orq_agent_host_boxes_1::agent_host::adapter::AgentAdapter;
    TestHostOptions { adapters: [(adapter.id(), adapter.clone())].into_iter().collect(), ..Default::default() }
}
/// `host.createThread()`.
pub async fn thread(host: &TestHost) -> String {
    host.create_thread(TestThreadInput::default()).await.unwrap()
}
/// `host.createThread({ threadId })`.
pub async fn thread_named(host: &TestHost, thread_id: &str) -> String {
    host.create_thread(TestThreadInput { thread_id: Some(thread_id.to_owned()), ..Default::default() }).await.unwrap()
}
pub async fn settle(host: &TestHost) {
    host.settle().await.unwrap();
}
pub async fn stop(host: &TestHost) {
    host.stop().await.unwrap();
}

// Commands

/// `host.orchestrator.command(threadId, name, body)`, under a fresh command id unless `body` names one. It has started when this returns.
pub fn command(host: &TestHost, thread_id: &str, name: &str, mut body: Value) -> Promise<Result<CommandReceiptResponse>> {
    if body.get("commandId").is_none() {
        body["commandId"] = json!(cmd());
    }
    host.orchestrator.command(thread_id, AgentChatCommandName::from_name(name).unwrap(), body)
}
/// An accepted [`command`]; its receipt's `seq`.
pub async fn send(host: &TestHost, thread_id: &str, name: &str, body: Value) -> i64 {
    command(host, thread_id, name, body).await.unwrap().seq
}
/// A `turn` of `input`, then the drain.
pub async fn turn(host: &TestHost, thread_id: &str, input: &str) -> i64 {
    let seq = send(host, thread_id, "turn", json!({ "input": input })).await;
    settle(host).await;
    seq
}
/// The refusal `result` is, with that code.
#[track_caller]
pub fn refused<T: std::fmt::Debug>(result: Result<T>, code: &str) -> AgentChatCommandError {
    let error = result.unwrap_err();
    let refusal = error.downcast_ref::<AgentChatCommandError>().unwrap_or_else(|| panic!("not a command error: {error}")).clone();
    assert_eq!(refusal.code.as_str(), code, "{error}");
    refusal
}

// The log

/// `host.store.logs.get(threadId) ?? []`.
pub fn log(host: &TestHost, thread_id: &str) -> Vec<Value> {
    host.store.logs.borrow().get(thread_id).into_iter().flatten().map(|event| rt::json::to_value(&**event)).collect()
}
/// Its events of one type.
pub fn events(host: &TestHost, thread_id: &str, r#type: &str) -> Vec<Value> {
    log(host, thread_id).into_iter().filter(|event| event["type"] == r#type).collect()
}
/// Its activity rows, in log order.
pub fn activities(host: &TestHost, thread_id: &str) -> Vec<Value> {
    events(host, thread_id, "thread.activity-appended").into_iter().map(|event| event["payload"]["activity"].clone()).collect()
}
/// Its activity rows of one kind.
pub fn rows(host: &TestHost, thread_id: &str, activity_kind: &str) -> Vec<Value> {
    activities(host, thread_id).into_iter().filter(|row| row["activityKind"] == activity_kind).collect()
}
/// The value at a JSON pointer of each; `null` where there is none.
pub fn pluck<'a>(values: impl IntoIterator<Item = &'a Value>, pointer: &str) -> Vec<Value> {
    values.into_iter().map(|value| value.pointer(pointer).cloned().unwrap_or_default()).collect()
}
/// `heads.get(threadId)`, `null` for none.
pub fn head(store: &FakeThreadStore, thread_id: &str) -> Value {
    rt::json::to_value(&store.heads.borrow().get(thread_id))
}

// The adapter's calls

pub fn count(adapter: &ScriptedAdapter, kind: ScriptedCallKind) -> usize {
    adapter.calls.borrow().iter().filter(|call| call.kind == kind).count()
}
/// The `detail` of each call of that kind; `null` for a call without one.
pub fn details(adapter: &ScriptedAdapter, kind: ScriptedCallKind) -> Vec<Value> {
    adapter.calls.borrow().iter().filter(|call| call.kind == kind).map(|call| call.detail.clone().unwrap_or_default()).collect()
}
pub fn kinds(adapter: &ScriptedAdapter) -> Vec<ScriptedCallKind> {
    adapter.calls.borrow().iter().map(|call| call.kind).collect()
}
/// The calls for one thread.
pub fn kinds_for(adapter: &ScriptedAdapter, thread_id: &str) -> Vec<ScriptedCallKind> {
    adapter.calls.borrow().iter().filter(|call| call.thread_id.as_deref() == Some(thread_id)).map(|call| call.kind).collect()
}
/// `adapter.lastStart`, `null` for none.
pub fn last_start(adapter: &ScriptedAdapter) -> Value {
    rt::json::to_value(&adapter.last_start())
}
/// `adapter.lastTurn`, `null` for none.
pub fn last_turn(adapter: &ScriptedAdapter) -> Value {
    rt::json::to_value(&adapter.last_turn())
}
/// `adapter.turnIds[at]`.
pub fn turn_id(adapter: &ScriptedAdapter, at: usize) -> String {
    adapter.turn_ids.borrow()[at].clone()
}

// Ingestion

/// An event as ingestion hands it to the sink.
pub fn sink_event(host: &TestHost, thread_id: &str, event_id: &str, r#type: &str, payload: Value) -> AppendableDomainEvent {
    rt::json::from_value(json!({
        "seq": 0, "eventId": event_id, "threadId": thread_id, "type": r#type, "payload": payload, "occurredAt": host.clock.now_iso(),
        "commandId": null, "causationEventId": null, "metadata": {},
    }))
    .unwrap()
}
/// One event through the orchestrator's sink.
pub async fn ingest(host: &TestHost, thread_id: &str, event_id: &str, r#type: &str, payload: Value) {
    let event = sink_event(host, thread_id, event_id, r#type, payload);
    host.orchestrator.ingestion_sink(thread_id, vec![event]).await.unwrap();
}
/// The provider finished: ingestion settles the session.
pub async fn end_turn(host: &TestHost, thread_id: &str) {
    let id = format!("turn-end-{}", next());
    ingest(host, thread_id, &id, "thread.session-set", json!({ "session": { "status": "ready", "activeTurnId": null } })).await;
}
/// An activity as ingestion writes it, now. `more` adds to it or replaces.
pub fn activity(host: &TestHost, id: &str, tone: &str, activity_kind: &str, summary: &str, more: Value) -> Value {
    let at = host.clock.now_iso();
    let mut activity = json!({
        "kind": "activity", "id": id, "tone": tone, "activityKind": activity_kind, "summary": summary, "payload": {}, "turnId": null,
        "createdAt": at, "updatedAt": at,
    });
    activity.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
    activity
}
/// That activity through the sink.
pub async fn append_activity(host: &TestHost, thread_id: &str, event_id: &str, activity: Value) {
    ingest(host, thread_id, event_id, "thread.activity-appended", json!({ "activity": activity })).await;
}
/// The orchestrator's sink, as ingestion is handed it.
pub fn sink_of(host: &TestHost) -> IngestionSink {
    let orchestrator = Rc::downgrade(&host.orchestrator);
    Rc::new(move |thread_id, events| {
        let appended = orchestrator.upgrade().map(|orchestrator| orchestrator.ingestion_sink(thread_id, events));
        Box::pin(async move {
            match appended {
                Some(appended) => appended.await,
                None => Ok(()),
            }
        })
    })
}
/// `createIngestion`'s options on the host's sink and clock, with a liveness registry of its own.
pub fn ingestion_options(host: &TestHost) -> IngestionOptions {
    let liveness = create_liveness_registry(LivenessRegistryOptions { clock: Some(host.clock.clone()), probe: None });
    IngestionOptions { clock: Some(host.clock.clone()), ..IngestionOptions::new(sink_of(host), liveness) }
}
/// `Object.assign(host.ingestion, createIngestion(options))`.
pub fn use_ingestion(host: &TestHost, options: IngestionOptions) {
    *host.ingestion.replacement.borrow_mut() = Some(create_ingestion(options));
}

/// A runtime event of the thread, now. `more` adds the ids, `raw`, `payload`.
pub fn runtime_event(host: &TestHost, thread_id: &str, r#type: &str, more: Value) -> RuntimeEvent {
    let mut event =
        json!({ "eventId": format!("ev-{}", next()), "threadId": thread_id, "createdAt": host.clock.now_iso(), "type": r#type, "payload": {} });
    event.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
    rt::json::from_value(event).unwrap()
}
pub fn emit(host: &TestHost, thread_id: &str, r#type: &str, more: Value) {
    host.adapter.emit(runtime_event(host, thread_id, r#type, more));
}

// Reads

/// `orchestrator.readThread(threadId, after)`.
pub async fn read(host: &TestHost, thread_id: &str, after_seq: Option<i64>) -> Value {
    rt::json::to_value(&host.orchestrator.read_thread(thread_id, after_seq, ThreadReadOptions::default()).await.unwrap())
}
pub async fn snapshot_with(host: &TestHost, thread_id: &str, options: ThreadReadOptions) -> Rc<ThreadSnapshotPayload> {
    match host.orchestrator.read_thread(thread_id, None, options).await.unwrap() {
        ThreadReadResponse::Snapshot { thread } => thread,
        ThreadReadResponse::Events { .. } => panic!("not a snapshot"),
    }
}
/// The thread of a snapshot read, as JSON.
pub async fn snapshot(host: &TestHost, thread_id: &str) -> Value {
    rt::json::to_value(&*snapshot_with(host, thread_id, ThreadReadOptions::default()).await)
}
/// `orchestrator.summary(threadId)`, `null` for none.
pub fn summary(host: &TestHost, thread_id: &str) -> Value {
    rt::json::to_value(&host.orchestrator.summary(thread_id))
}
/// A JSON array's elements.
#[track_caller]
pub fn list(value: &Value) -> &[Value] {
    value.as_array().unwrap_or_else(|| panic!("not an array: {value}"))
}
#[track_caller]
pub fn text(value: &Value) -> &str {
    value.as_str().unwrap_or_else(|| panic!("not a string: {value}"))
}
