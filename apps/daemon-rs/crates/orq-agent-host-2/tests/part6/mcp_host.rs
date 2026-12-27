//! The daemon routes the MCP reads, answered by the real host as its HTTP server answers them. Every body crosses JSON, as it crosses the socket.
use crate::common::*;
use orq_agent_host_orchestration_1::agent_host::orchestration::errors::status_for_code;
use orq_api_5::api_pkg::SessionSummary;
use orq_contracts_1::mcp::daemon_api_contract::{DaemonApi, DaemonMethod, DaemonResponse};
use orq_mcp_3::mcp::testing::FakeDaemonApi;
use orq_mcp_catalog_1::mcp::catalog::contract::{AnyOrquesterTool, CallContext, CallTurn, ScopeContext, ToolCaller, ToolRunResult};
use rt::LocalBoxFuture;
use rt::abort::AbortController;

/// The one thread these tests make.
pub const THREAD: &str = "thread-1";

pub fn wire(status: i64, body: &impl serde::Serialize) -> DaemonResponse {
    DaemonResponse { status, body: rt::json::parse(&rt::json::stringify(&to_value(body))).unwrap() }
}

/// What one test file's own `GET` routes answer; `None` for a path that is none of them.
pub type Routes = Rc<dyn Fn(TestHost, String, IndexMap<String, String>) -> LocalBoxFuture<'static, Result<Option<DaemonResponse>>>>;

/// `/api/sessions` with this tab, `…/thread` as `read_thread`, then `routes`. A command error is its envelope at its status.
pub fn host_api(host: &TestHost, tab: SessionSummary, routes: Routes) -> Rc<FakeDaemonApi> {
    let api = FakeDaemonApi::new();
    api.set_roots("/work");
    let host = host.clone();
    api.overrides.borrow_mut().request = Some(Rc::new(move |method, path, opts| {
        let (host, tab, routes) = (host.clone(), tab.clone(), routes.clone());
        Box::pin(async move {
            let answered = async {
                if method != DaemonMethod::Get {
                    return Ok(None);
                }
                if path == "/api/sessions" {
                    return Ok(Some(wire(200, &[tab])));
                }
                if path == agent_chat_routes::thread(THREAD) {
                    return Ok(Some(wire(200, &host.orchestrator.read_thread(THREAD, None, Default::default()).await?)));
                }
                routes(host, path.clone(), opts.query.unwrap_or_default()).await
            };
            match answered.await {
                Ok(Some(answer)) => Ok(answer),
                Ok(None) => Ok(wire(404, &json!({ "error": { "code": "NOT_FOUND", "message": format!("{method} {path}") } }))),
                Err(error) => match error.downcast_ref::<AgentChatCommandError>() {
                    Some(refused) => Ok(wire(status_for_code(refused.code), &refused.to_envelope())),
                    None => Err(error),
                },
            }
        })
    }));
    api
}

/// One call of a tool as an external caller (full trust), as the executor builds it for `/mcp`.
pub async fn run_tool(tool: &AnyOrquesterTool, args: Value, api: Rc<dyn DaemonApi>) -> Value {
    let args = zod::z::object(tool.input.clone()).strict().parse(&args).unwrap().as_object().unwrap().clone();
    let scope = ScopeContext { api, signal: AbortController::new().signal(), now: Rc::new(rt::time::now_ms), caller: ToolCaller::External };
    match tool.run(args, CallContext::new(scope, CallTurn::external())).await.unwrap() {
        ToolRunResult::Object(answer) => Value::Object(answer),
        ToolRunResult::Result(result) => to_value(&result),
    }
}
pub fn tool_named(family: &[AnyOrquesterTool], name: &str) -> AnyOrquesterTool {
    family.iter().find(|tool| tool.name == name).unwrap().clone()
}

/// An event as ingestion hands it to the orchestrator's sink.
pub fn sink_event(host: &TestHost, event_id: &str, r#type: &str, payload: Value) -> DomainEvent {
    domain_event(event_id, THREAD, &host.clock.now_iso(), r#type, payload)
}
pub async fn sink(host: &TestHost, events: Vec<DomainEvent>) {
    host.orchestrator.ingestion_sink(THREAD, events).await.unwrap();
}
/// A prompt as a live turn opens (§5.1): written with the idle session's null turnId and linked back by `userMessageId`, then the provider's id
/// adopted by a running session. Three appends.
pub async fn open_turn(host: &TestHost, message_id: &str, text: &str, turn_id: &str) {
    let sent = json!({ "messageId": message_id, "role": "user", "text": text, "streaming": false, "turnId": null });
    let start = json!({ "turnId": null, "messageId": message_id, "interactionMode": "default" });
    let running = json!({ "session": { "status": "running", "activeTurnId": turn_id } });
    for event in [
        sink_event(host, &format!("{message_id}:sent"), "thread.message-sent", sent),
        sink_event(host, &format!("{message_id}:start"), "thread.turn-start-requested", start),
        sink_event(host, &format!("{turn_id}:running"), "thread.session-set", running),
    ] {
        sink(host, vec![event]).await;
    }
}
/// The turn settles.
pub fn turn_ready(host: &TestHost, turn_id: &str) -> DomainEvent {
    sink_event(host, &format!("{turn_id}:ready"), "thread.session-set", json!({ "session": { "status": "ready", "activeTurnId": null } }))
}
