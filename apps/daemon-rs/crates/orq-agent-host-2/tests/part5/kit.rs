//! What this group's files share: events from the JSON the TS tests write, reads of the fake store, and the calls every test makes.
use indexmap::IndexMap;
use orq_agent_host_2::agent_host::orchestration::testing::{FakeThreadStore, ScriptedAdapter, ScriptedCall, ScriptedCallKind, TestHost};
use orq_agent_host_boxes_1::agent_host::adapter::{AgentAdapter, StartSessionInput};
use orq_agent_host_orchestration_1::agent_host::orchestration::continuation_prompt::is_continuation_prompt;
use orq_agent_host_orchestration_1::agent_host::orchestration::errors::is_agent_chat_command_error;
use orq_agent_host_support_1::agent_host::host_protocol::HostThreadResume;
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    AccountHome, AccountHomeKind, AgentAdapterId, AgentChatCommandName, DomainEvent, ModelSelection, RuntimeEvent, RuntimeMode, ThreadActivityItem,
    ThreadHead,
};
use rt::{Error, Promise, Result};
use serde_json::{Value, json};
use std::cell::Cell;
use std::rc::Rc;

pub const EPOCH_ISO: &str = "1970-01-01T00:00:00.000Z";

thread_local!(static COMMANDS: Cell<i64> = const { Cell::new(0) });
/// A fresh command id.
pub fn cmd() -> String {
    COMMANDS.set(COMMANDS.get() + 1);
    format!("cmd-{}", COMMANDS.get())
}

/// A domain event from its JSON; without a `seq` it is one the store has yet to stamp.
#[track_caller]
pub fn domain(mut event: Value) -> DomainEvent {
    if event.get("seq").is_none() {
        event["seq"] = json!(0);
    }
    let event: DomainEvent = serde_json::from_value(event).unwrap();
    assert!(event.event_type().is_some(), "the payload of {} reads", event.type_name());
    event
}

/// A runtime event from its JSON.
#[track_caller]
pub fn runtime(event: Value) -> RuntimeEvent {
    serde_json::from_value(event).unwrap()
}

/// An envelope with no command behind it.
#[track_caller]
pub fn host_event(event_id: &str, thread_id: &str, r#type: &str, payload: Value, occurred_at: &str) -> DomainEvent {
    domain(json!({
        "eventId": event_id, "threadId": thread_id, "type": r#type, "payload": payload, "occurredAt": occurred_at,
        "commandId": null, "causationEventId": null, "metadata": {}
    }))
}

/// `new Promise((resolve) => setImmediate(resolve))`: everything already settled has run its course.
pub async fn immediate() {
    for _ in 0..16 {
        rt::promise::tick().await;
    }
}

/// The thread's log as it stands.
pub fn log_of(store: &FakeThreadStore, thread_id: &str) -> Vec<Rc<DomainEvent>> {
    store.logs.borrow().get(thread_id).cloned().unwrap_or_default()
}

/// The thread's head, which must be there.
#[track_caller]
pub fn head_of(store: &FakeThreadStore, thread_id: &str) -> ThreadHead {
    store.heads.borrow().get(thread_id).cloned().expect("the head was persisted")
}

/// The activity an event appended.
pub fn activity_of(event: &DomainEvent) -> Option<&Rc<ThreadActivityItem>> {
    event.as_activity_appended().map(|event| &event.payload.activity)
}

/// Every activity the thread's log appended.
pub fn activities(store: &FakeThreadStore, thread_id: &str) -> Vec<Rc<ThreadActivityItem>> {
    log_of(store, thread_id).iter().filter_map(|event| activity_of(event).cloned()).collect()
}

/// The calls of one kind the adapter took.
pub fn calls(adapter: &ScriptedAdapter, kind: ScriptedCallKind) -> Vec<ScriptedCall> {
    adapter.calls.borrow().iter().filter(|call| call.kind == kind).cloned().collect()
}

/// The sends whose prompt is a continuation's.
pub fn continuation_sends<S: ?Sized>(host: &TestHost<S>) -> usize {
    let prompt = |call: &ScriptedCall| call.detail.as_ref().and_then(|detail| detail["input"].as_str()).unwrap_or_default().to_owned();
    calls(&host.adapter, ScriptedCallKind::SendTurn).iter().filter(|call| is_continuation_prompt(&prompt(call))).count()
}

/// One command, answered.
pub async fn command<S: ?Sized>(host: &TestHost<S>, thread_id: &str, name: AgentChatCommandName, fields: Value) -> Result<()> {
    let mut body = json!({ "commandId": cmd() });
    body.as_object_mut().unwrap().extend(fields.as_object().unwrap().clone());
    host.orchestrator.command(thread_id, name, body).await.map(drop)
}

/// A `/turn`, settled.
pub async fn turn<S: ?Sized>(host: &TestHost<S>, thread_id: &str, input: &str) {
    command(host, thread_id, AgentChatCommandName::Turn, json!({ "input": input })).await.unwrap();
    host.settle().await.unwrap();
}

/// One call of ingestion's sink.
pub async fn sink<S: ?Sized>(host: &TestHost<S>, thread_id: &str, events: Vec<DomainEvent>) {
    host.orchestrator.ingestion_sink(thread_id, events).await.unwrap();
}

/// `continuationEnabled: () => answer`.
pub fn always(answer: bool) -> Option<Rc<dyn Fn(&str) -> bool>> {
    Some(Rc::new(move |_| answer))
}

/// `{ [id]: adapter }`.
pub fn only(adapter: &Rc<ScriptedAdapter>) -> IndexMap<AgentAdapterId, Rc<ScriptedAdapter>> {
    IndexMap::from([(adapter.id(), adapter.clone())])
}

/// `resume: { home: "account", conversationId }`.
pub fn resume(conversation_id: &str) -> Option<HostThreadResume> {
    Some(HostThreadResume { home: AccountHomeKind::Account, conversation_id: conversation_id.to_owned() })
}

/// The failure of a call that must fail with the command error `code`.
#[track_caller]
pub fn assert_code<T>(answer: Result<T>, code: &str) -> Error {
    let error = answer.err().expect("the call is refused");
    assert!(is_agent_chat_command_error(&error), "{error:?}");
    assert_eq!(error.code(), Some(code), "{error:?}");
    error
}

/// A session started behind the orchestrator's back.
pub fn start_session(adapter: &ScriptedAdapter, thread_id: &str) -> Promise<Result<orq_api_agent_chat_13::api_pkg::agent_chat::ProviderSession>> {
    adapter.start_session(StartSessionInput::new(
        thread_id,
        "/work/project",
        AccountHome { kind: AccountHomeKind::Account, account_id: None, path: "/tmp/home/acc1".to_owned() },
        ModelSelection { model: "test-model".to_owned(), ..Default::default() },
        RuntimeMode::ApprovalRequired,
    ))
}
