//! What these files share: commands as JSON bodies, events as ingestion delivers them, readings of a test host, and its server's client.
pub use indexmap::IndexMap;
pub use orq_agent_host_2::agent_host::orchestration::testing::scripted_adapter::default_scripted_capabilities;
pub use orq_agent_host_2::agent_host::orchestration::testing::{
    ScriptedAdapter, ScriptedAdapterOptions, ScriptedCallKind, TestHost, TestHostOptions, TestThreadInput, create_scripted_adapter, create_test_host,
    history_events, open_approval, push_activity,
};
pub use orq_agent_host_boxes_1::agent_host::adapter::AgentAdapter;
pub use orq_agent_host_orchestration_1::agent_host::orchestration::errors::AgentChatCommandError;
use orq_agent_host_server_1::agent_host::server::http_server::AgentHostServerOptions;
pub use orq_api_agent_chat_13::api_pkg::agent_chat::*;
use rt::http::{ClientRequest, IncomingMessage, RequestOptions};
pub use rt::testing::{TempDir, temp_dir};
pub use rt::{Deferred, Error, Promise, Result, json::to_value};
pub use serde_json::{Value, json};
pub use std::cell::{Cell, RefCell};
pub use std::rc::Rc;

/// One command, started at once; nothing is settled after it.
pub fn command<S: ?Sized>(host: &TestHost<S>, thread_id: &str, name: &str, body: Value) -> Promise<Result<CommandReceiptResponse>> {
    host.orchestrator.command(thread_id, AgentChatCommandName::from_name(name).unwrap(), body)
}
/// An event as ingestion hands it over, stamped `at`.
pub fn domain_event(event_id: &str, thread_id: &str, at: &str, r#type: &str, payload: Value) -> DomainEvent {
    serde_json::from_value(json!({
        "seq": 0, "eventId": event_id, "threadId": thread_id, "type": r#type, "payload": payload,
        "occurredAt": at, "commandId": null, "causationEventId": null, "metadata": {},
    }))
    .unwrap()
}
/// A `thread.activity-appended` of one row: `fields` over a tool row of no turn, made at `at`.
pub fn activity_event(event_id: &str, thread_id: &str, at: &str, fields: Value) -> DomainEvent {
    let mut row = json!({ "kind": "activity", "tone": "tool", "payload": {}, "turnId": null, "createdAt": at, "updatedAt": at });
    for (key, value) in fields.as_object().unwrap() {
        row[key] = value.clone();
    }
    domain_event(event_id, thread_id, at, "thread.activity-appended", json!({ "activity": row }))
}
/// A runtime event from its JSON.
pub fn runtime_event(value: Value) -> RuntimeEvent {
    serde_json::from_value(value).unwrap_or_else(|error| panic!("{error}"))
}

/// The thread's log.
pub fn log(host: &TestHost, thread_id: &str) -> Vec<Rc<DomainEvent>> {
    host.store.logs.borrow().get(thread_id).cloned().unwrap_or_default()
}
/// Every activity in it.
pub fn activities(events: &[Rc<DomainEvent>]) -> Vec<Rc<ThreadActivityItem>> {
    events.iter().filter_map(|event| Some(event.as_activity_appended()?.payload.activity.clone())).collect()
}
/// Every message in it.
pub fn messages(events: &[Rc<DomainEvent>]) -> Vec<ThreadMessageSentPayload> {
    events.iter().filter_map(|event| Some(event.as_message_sent()?.payload.clone())).collect()
}
/// These adapters, the first being the host's.
pub fn adapters(adapters: &[&Rc<ScriptedAdapter>]) -> IndexMap<AgentAdapterId, Rc<ScriptedAdapter>> {
    adapters.iter().map(|adapter| (adapter.id(), (*adapter).clone())).collect()
}
/// A scripted adapter of this provider.
pub fn scripted(id: AgentAdapterId) -> Rc<ScriptedAdapter> {
    create_scripted_adapter(ScriptedAdapterOptions { id: Some(id), ..Default::default() })
}

/// The bearer every server here takes.
pub const TOKEN: &str = "test-token";

/// A host's server on a socket in `dir`, with none of the optional hooks.
pub fn server_options(host: &TestHost, dir: &TempDir) -> AgentHostServerOptions {
    AgentHostServerOptions {
        orchestrator: host.orchestrator.clone(),
        store: host.store.clone(),
        logger: host.logger.clone(),
        host_instance_id: "host-test".into(),
        token: TOKEN.into(),
        socket_path: dir.join("agent-host.sock"),
        tmp_dir: dir.join("tmp"),
        home_dirs: vec![],
        secret_literals: Rc::default(),
        is_allowed_cwd: None,
        started_at: "1970-01-01T00:00:00.000Z".into(),
        pid: None,
        code_stamp: None,
        on_stop: Rc::new(|| Box::pin(async { Ok(AgentHostStopResponse { ok: true, ..Default::default() }) })),
        after_stop_response: None,
        add_provider_watcher: None,
        session_tools_refresh: None,
        generation: None,
        on_retire: None,
        on_unretire: None,
    }
}

/// An answer: its status, and its body read as JSON (`null` when empty).
#[derive(Clone, Debug, PartialEq)]
pub struct Reply {
    pub status: u16,
    pub body: Value,
}
impl Reply {
    /// `body.error.code`.
    pub fn code(&self) -> &str {
        self.body["error"]["code"].as_str().unwrap_or_default()
    }
}

/// A request on that socket, not yet ended.
pub fn open_request(socket_path: &str, method: &str, path: &str, headers: Vec<(String, String)>) -> ClientRequest {
    rt::http::request(RequestOptions {
        socket_path: Some(socket_path.into()),
        method: Some(method.into()),
        path: Some(path.into()),
        headers: headers.into(),
        ..Default::default()
    })
    .unwrap()
}
pub fn bearer(token: &str) -> (String, String) {
    ("authorization".into(), format!("Bearer {token}"))
}
pub async fn read_reply(response: IncomingMessage) -> Reply {
    let text = response.collect_text().await.unwrap();
    let body = if text.is_empty() { Value::Null } else { rt::json::parse(&text).unwrap() };
    Reply { status: response.status_code(), body }
}
/// A request with a raw body, whole.
pub async fn send(socket_path: &str, method: &str, path: &str, token: &str, content_type: &str, body: Option<Vec<u8>>) -> Reply {
    let mut headers = vec![bearer(token)];
    if let Some(body) = &body {
        headers.push(("content-type".into(), content_type.into()));
        headers.push(("content-length".into(), body.len().to_string()));
    }
    let request = open_request(socket_path, method, path, headers);
    let response = request.response();
    match body {
        Some(body) => request.end_with(body),
        None => request.end(),
    }
    read_reply(response.await.unwrap()).await
}
/// A JSON request, whole.
pub async fn call(socket_path: &str, method: &str, path: &str, token: &str, body: Option<Value>) -> Reply {
    send(socket_path, method, path, token, "application/json", body.map(|body| rt::json::stringify(&body).into_bytes())).await
}
