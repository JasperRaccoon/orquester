//! Port of apps/daemon/src/agent-host/mcp-apps.test.ts
//!
//! The host's MCP App requests (spec 2026-10-14 §3): the app resolved from its stored row (own server and tool only), every request run
//! against THAT server through the adapter's live session, the visibility rule, the bounds, and the model context.
use super::*;
use orq_agent_host_boxes_1::agent_host::adapter::*;
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    AdapterCapabilities, AgentAdapterId, ApprovalDecision, McpAppCallToolResult, ProviderSession, ProviderSnapshot, ThreadSnapshot,
};
use rt::Promise;
use std::cell::RefCell;

fn reference() -> Value {
    json!({
        "attachmentId": "thread_1-0f8fad5b-d9cb-469f-a165-70867728950e-html",
        "server": "charts",
        "tool": "show_chart",
        "resourceUri": "ui://charts/view"
    })
}

fn row(data: Value, activity_kind: &str) -> ThreadItem {
    rt::json::from_value(json!({
        "kind": "activity",
        "id": "item-1",
        "tone": "tool",
        "activityKind": activity_kind,
        "summary": "charts: show_chart",
        "payload": { "itemType": "mcp_tool_call", "status": "completed", "data": data },
        "turnId": "t1",
        "createdAt": "2026-10-14T00:00:00.000Z",
        "updatedAt": "2026-10-14T00:00:00.000Z"
    }))
    .unwrap()
}

fn app_row() -> ThreadItem {
    row(json!({ "server": "charts", "tool": "show_chart", "arguments": {}, "mcpApp": reference() }), "tool.completed")
}

type Calls = Rc<RefCell<Vec<(&'static str, Value)>>>;
type Contexts = Rc<RefCell<Vec<(String, Option<McpAppModelContext>)>>>;

struct FakeApps {
    calls: Calls,
    contexts: Contexts,
    model_context: bool,
    list_tools_fails: Option<Error>,
    read_resource_fails: Option<Error>,
}

fn tool(name: &str, title: Option<&str>, read_only: bool, meta: Option<Value>) -> AdapterMcpTool {
    AdapterMcpTool { name: name.into(), title: title.map(Into::into), read_only, meta, definition: json!({ "name": name }) }
}

impl AdapterMcpApps for FakeApps {
    fn model_context(&self) -> bool {
        self.model_context
    }
    fn list_tools(&self, thread_id: &str, server: &str) -> Promise<Result<Vec<AdapterMcpTool>>> {
        self.calls.borrow_mut().push(("listTools", json!({ "threadId": thread_id, "server": server })));
        if let Some(error) = &self.list_tools_fails {
            return Promise::resolved(Err(error.clone()));
        }
        Promise::resolved(Ok(vec![
            tool("show_chart", Some("Show chart"), true, Some(json!({ "ui": { "visibility": ["model", "app"] } }))),
            tool("reset", None, false, None),
            tool("secret", None, false, Some(json!({ "ui": { "visibility": ["model"] } }))),
        ]))
    }
    fn call_tool(&self, thread_id: &str, input: McpAppCallToolInput) -> Promise<Result<McpAppCallToolResult>> {
        let McpAppCallToolInput { server, tool, arguments } = input;
        self.calls.borrow_mut().push(("callTool", json!({ "threadId": thread_id, "server": server, "tool": tool, "arguments": arguments })));
        Promise::resolved(Ok(McpAppCallToolResult {
            content: vec![json!({ "type": "text", "text": "ok" })],
            structured_content: Some(Value::Null),
            is_error: None,
            meta: Some(Value::Null),
        }))
    }
    fn read_resource(&self, thread_id: &str, input: McpAppReadResourceInput) -> Promise<Result<McpAppResourceContents>> {
        let McpAppReadResourceInput { server, uri } = input;
        self.calls.borrow_mut().push(("readResource", json!({ "threadId": thread_id, "server": server, "uri": uri })));
        if let Some(error) = &self.read_resource_fails {
            return Promise::resolved(Err(error.clone()));
        }
        Promise::resolved(Ok(McpAppResourceContents { contents: vec![json!({ "uri": uri, "text": "x" })] }))
    }
    fn set_model_context(&self, _thread_id: &str, key: &str, context: Option<McpAppModelContext>) {
        self.contexts.borrow_mut().push((key.to_owned(), context));
    }
}

/// An adapter with nothing but its `mcp_apps`.
struct FakeAdapter(Option<Rc<FakeApps>>);

#[rustfmt::skip]
impl AgentAdapter for FakeAdapter {
    fn id(&self) -> AgentAdapterId { unreachable!() }
    fn capabilities(&self) -> Rc<AdapterCapabilities> { unreachable!() }
    fn start_session(&self, _: StartSessionInput) -> Promise<Result<ProviderSession>> { unreachable!() }
    fn send_turn(&self, _: SendTurnInput) -> Promise<Result<SendTurnResult>> { unreachable!() }
    fn interrupt_turn(&self, _: &str, _: Option<&str>) -> Promise<Result<()>> { unreachable!() }
    fn respond_to_approval(&self, _: &str, _: &str, _: ApprovalDecision, _: ApprovalResponseOptions) -> Promise<Result<()>> { unreachable!() }
    fn respond_to_user_input(&self, _: &str, _: &str, _: Map<String, Value>, _: UserInputResponseOptions) -> Promise<Result<()>> { unreachable!() }
    fn compact(&self, _: &str) -> Promise<Result<()>> { unreachable!() }
    fn read_thread(&self, _: &str) -> Promise<Result<ThreadSnapshot>> { unreachable!() }
    fn rollback_thread(&self, _: &str, _: i64, _: Option<RollbackTarget>) -> Promise<Result<Option<ProviderSession>>> { unreachable!() }
    fn list_sessions(&self) -> Vec<ProviderSession> { unreachable!() }
    fn has_session(&self, _: &str) -> bool { unreachable!() }
    fn stop_session(&self, _: &str, _: StopSessionOptions) -> Promise<Result<()>> { unreachable!() }
    fn stop_all(&self) -> Promise<Result<()>> { unreachable!() }
    fn refresh_snapshot(&self, _: RefreshSnapshotInput) -> Promise<Result<ProviderSnapshot>> { unreachable!() }
    fn pending_snapshot(&self, _: &str) -> ProviderSnapshot { unreachable!() }
    fn events(&self) -> Rc<dyn RuntimeEventStream> { unreachable!() }
    fn mcp_apps(&self) -> Option<Rc<dyn AdapterMcpApps>> {
        self.0.clone().map(|apps| apps as Rc<dyn AdapterMcpApps>)
    }
}

struct Options {
    item: Option<ThreadItem>,
    /// TS `apps: null`: the adapter has no `mcpApps`.
    without_apps: bool,
    model_context: bool,
    list_tools_fails: Option<Error>,
    read_resource_fails: Option<Error>,
}
impl Default for Options {
    fn default() -> Self {
        Self { item: Some(app_row()), without_apps: false, model_context: true, list_tools_fails: None, read_resource_fails: None }
    }
}

struct Setup {
    deps: McpAppRequestDeps,
    calls: Calls,
    contexts: Contexts,
}
impl Setup {
    async fn run(&self, operation: McpAppOperation, body: Value) -> Value {
        run_mcp_app_request(&self.deps, operation, &body).await.unwrap()
    }
    async fn refusal(&self, operation: McpAppOperation, body: Value) -> AgentChatCommandError {
        let error = run_mcp_app_request(&self.deps, operation, &body).await.expect_err("expected a refusal");
        error.downcast_ref::<AgentChatCommandError>().unwrap_or_else(|| panic!("{error}")).clone()
    }
    fn last_call(&self) -> (&'static str, Value) {
        self.calls.borrow().last().unwrap().clone()
    }
}

fn setup(options: Options) -> Setup {
    let Options { item, without_apps, model_context, list_tools_fails, read_resource_fails } = options;
    let (calls, contexts) = (Calls::default(), Contexts::default());
    let apps = FakeApps { calls: calls.clone(), contexts: contexts.clone(), model_context, list_tools_fails, read_resource_fails };
    let deps = McpAppRequestDeps {
        thread_id: "thread-1".into(),
        adapter: Some(Rc::new(FakeAdapter((!without_apps).then(|| Rc::new(apps))))),
        read_item: Rc::new(move |_| {
            let item = item.clone();
            Box::pin(async move { Ok(item) })
        }),
    };
    Setup { deps, calls, contexts }
}

/// a row with no app, another server's app, or not a completed row is ITEM_NOT_FOUND
#[rt::test]
async fn a_row_without_its_own_app_is_item_not_found() {
    for item in [
        None,
        Some(row(json!({ "server": "charts", "tool": "show_chart" }), "tool.completed")),
        Some(row(json!({ "server": "other", "tool": "show_chart", "mcpApp": reference() }), "tool.completed")),
        Some(row(json!({ "server": "charts", "tool": "show_chart", "mcpApp": reference() }), "tool.updated")),
    ] {
        let host = setup(Options { item, ..Options::default() });
        let answer = host.refusal(McpAppOperation::ToolInfo, json!({ "itemId": "item-1", "name": "show_chart" })).await;
        assert_eq!(answer.code, AgentChatErrorCode::ItemNotFound);
        assert_eq!(host.calls.borrow().len(), 0, "nothing reaches a server");
    }
}

/// tool-info answers what the app's own server says
#[rt::test]
async fn tool_info_answers_what_the_apps_own_server_says() {
    let host = setup(Options::default());
    assert_eq!(
        host.run(McpAppOperation::ToolInfo, json!({ "itemId": "item-1", "name": "show_chart" })).await,
        json!({ "callable": true, "readOnly": true, "title": "Show chart", "tool": { "name": "show_chart" }, "modelContext": true })
    );
    assert_eq!(
        host.run(McpAppOperation::ToolInfo, json!({ "itemId": "item-1", "name": "secret" })).await,
        json!({ "callable": false, "readOnly": false, "tool": { "name": "secret" }, "modelContext": true })
    );
    assert_eq!(
        host.run(McpAppOperation::ToolInfo, json!({ "itemId": "item-1", "name": "missing" })).await,
        json!({ "callable": false, "readOnly": false, "modelContext": true })
    );
    assert_eq!(host.calls.borrow()[0], ("listTools", json!({ "threadId": "thread-1", "server": "charts" })));
}

/// tools/call reaches only the app's own server, and never a tool hidden from apps
#[rt::test]
async fn tools_call_reaches_only_the_apps_own_server() {
    let host = setup(Options::default());
    // A `server` in the body is not the app's to choose.
    let body = json!({ "itemId": "item-1", "name": "reset", "arguments": { "hard": true }, "server": "elsewhere" });
    let result = host.run(McpAppOperation::CallTool, body).await;
    assert_eq!(result, json!({ "content": [{ "type": "text", "text": "ok" }] }));
    let input = json!({ "threadId": "thread-1", "server": "charts", "tool": "reset", "arguments": { "hard": true } });
    assert_eq!(host.last_call(), ("callTool", input));
    for name in ["secret", "missing"] {
        let answer = host.refusal(McpAppOperation::CallTool, json!({ "itemId": "item-1", "name": name, "arguments": {} })).await;
        assert_eq!(answer.code, AgentChatErrorCode::CommandRejected);
    }
    assert_eq!(host.calls.borrow().iter().filter(|(method, _)| *method == "callTool").count(), 1);
}

/// resources/read reads from the app's own server
#[rt::test]
async fn resources_read_reads_from_the_apps_own_server() {
    let host = setup(Options::default());
    assert_eq!(
        host.run(McpAppOperation::ReadResource, json!({ "itemId": "item-1", "uri": "ui://charts/data" })).await,
        json!({ "contents": [{ "uri": "ui://charts/data", "text": "x" }] })
    );
    assert_eq!(host.last_call(), ("readResource", json!({ "threadId": "thread-1", "server": "charts", "uri": "ui://charts/data" })));
}

/// malformed bodies are INVALID_COMMAND before anything runs
#[rt::test]
async fn malformed_bodies_are_invalid_command_before_anything_runs() {
    let host = setup(Options::default());
    for (operation, body) in [
        (McpAppOperation::ToolInfo, json!({})),
        (McpAppOperation::ToolInfo, json!({ "itemId": "item-1" })),
        (McpAppOperation::CallTool, json!({ "itemId": "item-1", "name": "reset", "arguments": [1] })),
        (McpAppOperation::ReadResource, json!({ "itemId": "item-1", "uri": "" })),
        (McpAppOperation::ReadResource, json!({ "itemId": "item-1", "uri": "x".repeat(5000) })),
        (McpAppOperation::ModelContext, json!({ "itemId": "item-1", "content": [{ "type": "image", "data": "" }] })),
        (McpAppOperation::ModelContext, json!({ "itemId": "item-1", "structuredContent": [1] })),
        (McpAppOperation::ModelContext, json!({ "itemId": "item-1", "content": [{ "type": "text", "text": "x".repeat(17 * 1024) }] })),
    ] {
        let label = format!("{} {}", operation.as_str(), str16::slice(&rt::json::stringify(&body), 0, 60));
        assert_eq!(host.refusal(operation, body).await.code, AgentChatErrorCode::InvalidCommand, "{label}");
    }
    assert_eq!(host.calls.borrow().iter().filter(|(method, _)| *method != "listTools").count(), 0);
}

/// model context is kept per app for the next turn, and cleared by blank text
#[rt::test]
async fn model_context_is_kept_per_app_and_cleared_by_blank_text() {
    let host = setup(Options::default());
    let body = json!({ "itemId": "item-1", "content": [{ "type": "text", "text": "3 points" }], "structuredContent": { "points": 3 } });
    host.run(McpAppOperation::ModelContext, body).await;
    host.run(McpAppOperation::ModelContext, json!({ "itemId": "item-1", "content": [] })).await;
    let contexts = host.contexts.borrow().clone();
    let kept = McpAppModelContext { server: "charts".into(), tool: "show_chart".into(), text: "3 points\n{\"points\":3}".into() };
    assert_eq!(contexts.iter().map(|(_, context)| context.clone()).collect::<Vec<_>>(), [Some(kept), None]);
    assert_eq!(contexts[0].0, contexts[1].0, "clearing the app addresses the context it set");
    let grok_like = setup(Options { model_context: false, ..Options::default() });
    let answer = grok_like.refusal(McpAppOperation::ModelContext, json!({ "itemId": "item-1", "content": [] })).await;
    assert_eq!(answer.code, AgentChatErrorCode::CommandRejected);
    let info = grok_like.run(McpAppOperation::ToolInfo, json!({ "itemId": "item-1", "name": "show_chart" })).await;
    assert_eq!(info["modelContext"], json!(false));
}

/// a stopped session, a provider failure and an adapter without MCP Apps are refusals the app can show
#[rt::test]
async fn provider_failures_are_refusals_the_app_can_show() {
    let stopped = setup(Options { list_tools_fails: Some(McpAppSessionUnavailableError::default().into()), ..Options::default() });
    let answer = stopped.refusal(McpAppOperation::CallTool, json!({ "itemId": "item-1", "name": "reset", "arguments": {} })).await;
    assert_eq!(stopped.last_call().0, "listTools", "the refusal came from the stopped session");
    assert_eq!(answer.code, AgentChatErrorCode::CommandRejected);

    let failing = setup(Options { read_resource_fails: Some(Error::new("server crashed")), ..Options::default() });
    let failed = failing.refusal(McpAppOperation::ReadResource, json!({ "itemId": "item-1", "uri": "ui://x" })).await;
    assert_eq!(failed.code, AgentChatErrorCode::CommandRejected);
    assert!(failed.message.contains("server crashed"), "{}", failed.message);

    let none = setup(Options { without_apps: true, ..Options::default() });
    let answer = none.refusal(McpAppOperation::ReadResource, json!({ "itemId": "item-1", "uri": "ui://x" })).await;
    assert_eq!(answer.code, AgentChatErrorCode::CommandRejected);
}
