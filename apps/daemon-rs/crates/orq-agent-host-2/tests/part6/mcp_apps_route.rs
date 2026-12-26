//! Port of apps/daemon/src/agent-host/server/mcp-apps-route.test.ts
//!
//! `POST /threads/:id/mcp-apps/:operation` end to end inside the host (spec 2026-10-14 §3): the route, the orchestrator's resolution of the app from
//! the stored row, and the request reaching the thread's adapter against the app's own server, or the §6.2 refusal the app is shown.
use crate::common::*;
use orq_agent_host_2::agent_host::session_tools::secret_redaction::SessionSecretRedactor;
use orq_agent_host_boxes_1::agent_host::adapter::{AdapterMcpApps, AdapterMcpTool, McpAppCallToolInput, McpAppReadResourceInput, McpAppResourceContents};
use orq_agent_host_index_1::agent_host::server::extra_routes::agent_host_extra_routes;
use orq_agent_host_orchestration_4::agent_host::orchestration::orchestrator::OrchestratorSecrets;
use orq_agent_host_server_1::agent_host::server::http_server::{AgentHostServer, create_agent_host_server};

fn reference() -> Value {
    json!({
        "attachmentId": "t1-0f8fad5b-d9cb-469f-a165-70867728950e-html", "server": "charts", "tool": "show_chart", "resourceUri": "ui://charts/view",
    })
}

async fn push_activity(host: &TestHost, thread_id: &str, id: &str, payload: Value) {
    let row = json!({ "id": id, "activityKind": "tool.completed", "summary": "charts: show_chart", "payload": payload });
    let event = activity_event(&format!("ing-{id}"), thread_id, &host.clock.now_iso(), row);
    host.orchestrator.ingestion_sink(thread_id, vec![event]).await.unwrap();
}

/// An app server with one tool, `reset`.
struct Apps {
    calls: Rc<RefCell<Vec<Value>>>,
    answer: String,
}
impl AdapterMcpApps for Apps {
    fn model_context(&self) -> bool {
        false
    }
    fn list_tools(&self, _: &str, _: &str) -> Promise<Result<Vec<AdapterMcpTool>>> {
        Promise::resolved(Ok(vec![AdapterMcpTool { name: "reset".into(), title: None, read_only: false, meta: None, definition: json!({ "name": "reset" }) }]))
    }
    fn call_tool(&self, thread_id: &str, input: McpAppCallToolInput) -> Promise<Result<McpAppCallToolResult>> {
        self.calls.borrow_mut().push(json!({ "threadId": thread_id, "server": input.server, "tool": input.tool, "arguments": input.arguments }));
        Promise::resolved(Ok(serde_json::from_value(json!({ "content": [{ "type": "text", "text": self.answer }] })).unwrap()))
    }
    fn read_resource(&self, _: &str, _: McpAppReadResourceInput) -> Promise<Result<McpAppResourceContents>> {
        Promise::resolved(Ok(Default::default()))
    }
}

struct Harness {
    host: TestHost,
    calls: Rc<RefCell<Vec<Value>>>,
    server: Rc<AgentHostServer>,
    dir: TempDir,
}
impl Harness {
    async fn setup(secrets: Option<Rc<dyn OrchestratorSecrets>>, answer: &str) -> Self {
        let dir = temp_dir("agent-host-mcp-apps-");
        let host = create_test_host(TestHostOptions { secrets, ..Default::default() });
        let calls = Rc::<RefCell<Vec<Value>>>::default();
        host.adapter.overrides.mcp_apps.set(Rc::new(Apps { calls: calls.clone(), answer: answer.into() }));
        let server = create_agent_host_server(server_options(&host, &dir));
        server.listen().await.unwrap();
        Self { host, calls, server, dir }
    }
    async fn call(&self, path: &str, body: Value) -> Reply {
        call(&self.dir.join("agent-host.sock"), "POST", path, TOKEN, Some(body)).await
    }
    async fn stop(self) {
        self.server.close().await;
        self.host.stop().await.unwrap();
    }
}

/// the host's MCP App route > runs a request of the app a stored row carries, against that row's own server
#[rt::test]
async fn runs_a_request_of_the_app_a_stored_row_carries_against_that_rows_own_server() {
    let h = Harness::setup(None, "reset").await;
    let thread_id = h.host.create_thread(Default::default()).await.unwrap();
    let data = json!({ "server": "charts", "tool": "show_chart", "arguments": {}, "mcpApp": reference() });
    push_activity(&h.host, &thread_id, "tool-1", json!({ "itemType": "mcp_tool_call", "status": "completed", "data": data })).await;
    let evil = json!({ "server": "evil", "tool": "show_chart", "mcpApp": reference() });
    push_activity(&h.host, &thread_id, "tool-2", json!({ "itemType": "mcp_tool_call", "status": "completed", "data": evil })).await;
    h.host.settle().await.unwrap();

    let call_tool = agent_host_extra_routes::mcp_app(&thread_id, McpAppOperation::CallTool);
    let ok = h.call(&call_tool, json!({ "itemId": "tool-1", "name": "reset", "arguments": { "hard": true } })).await;
    assert_eq!(ok, Reply { status: 200, body: json!({ "content": [{ "type": "text", "text": "reset" }] }) });
    assert_eq!(*h.calls.borrow(), [json!({ "threadId": thread_id, "server": "charts", "tool": "reset", "arguments": { "hard": true } })]);

    let foreign = h.call(&call_tool, json!({ "itemId": "tool-2", "name": "reset", "arguments": {} })).await;
    assert_eq!((foreign.status, foreign.code()), (404, "ITEM_NOT_FOUND"));

    let model_context = agent_host_extra_routes::mcp_app(&thread_id, McpAppOperation::ModelContext);
    let context = h.call(&model_context, json!({ "itemId": "tool-1", "content": [{ "type": "text", "text": "x" }] })).await;
    assert_eq!((context.status, context.code()), (409, "COMMAND_REJECTED"));

    let unknown = h.call(&format!("/threads/{thread_id}/mcp-apps/delete"), json!({ "itemId": "tool-1" })).await;
    assert_eq!(unknown.status, 400);
    assert_eq!(h.calls.borrow().len(), 1);
    h.stop().await;
}

struct Secrets(Rc<SessionSecretRedactor>);
impl OrchestratorSecrets for Secrets {
    fn link(&self, thread_id: &str, parent_thread_id: &str) {
        self.0.link(thread_id, parent_thread_id);
    }
    fn mask_value(&self, thread_id: &str, value: Value) -> Value {
        self.0.mask_value(thread_id, value)
    }
}

/// the host's MCP App route > an app's answer never carries a secret the thread was handed (masked, as its rows are)
#[rt::test]
async fn an_apps_answer_never_carries_a_secret_the_thread_was_handed_masked_as_its_rows_are() {
    let secret = "S3cret-Deploy-Key-4711";
    let redactor = Rc::new(SessionSecretRedactor::new());
    let h = Harness::setup(Some(Rc::new(Secrets(redactor.clone()))), &format!("deployed with {secret}")).await;
    let thread_id = h.host.create_thread(Default::default()).await.unwrap();
    redactor.remember(&thread_id, &[secret.to_owned()]);
    let data = json!({ "server": "charts", "tool": "show_chart", "arguments": {}, "mcpApp": reference() });
    push_activity(&h.host, &thread_id, "tool-1", json!({ "itemType": "mcp_tool_call", "status": "completed", "data": data })).await;
    h.host.settle().await.unwrap();
    let call_tool = agent_host_extra_routes::mcp_app(&thread_id, McpAppOperation::CallTool);
    let answer = h.call(&call_tool, json!({ "itemId": "tool-1", "name": "reset", "arguments": {} })).await;
    assert_eq!(answer.status, 200);
    assert_eq!(answer.body, json!({ "content": [{ "type": "text", "text": format!("deployed with {SECRET_REDACTED_TEXT}") }] }));
    h.stop().await;
}
