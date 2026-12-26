//! What the TS tests of this group each declare for themselves: the calling chat, one call through the executor, and how a result, a
//! card and the fake daemon's record are read.
use mcp_sdk::types::CallToolResult;
use orq_api_agent_chat_13::api_pkg::agent_chat::RuntimeMode;
use orq_config_3::config_pkg::AgentAdapterId;
use orq_contracts_1::mcp::daemon_api_contract::{DaemonApi, DaemonMethod, DaemonResponse};
use orq_mcp_3::mcp::testing::{FakeDaemonApi, ResponderCall};
use orq_mcp_7::mcp::executor::{CallEnv, ExecutorDeps, ToolCall, execute_tool_call};
use orq_mcp_catalog_1::mcp::catalog::approval_double::FakeApprovalPort;
use orq_mcp_catalog_1::mcp::catalog::contract::{
    AnyOrquesterTool, ApprovalPort, ApprovalRequest, CallContext, CallTurn, ScopeContext, ThreadCaller, ToolCaller,
};
use rt::abort::AbortSignal;
use rt::fs::{MkdirOptions, sync};
use rt::json;
use rt::testing::{TempDir, temp_dir};
use serde::Serialize;
use serde_json::{Value, json};
use std::rc::Rc;
use zod::z;

pub const EXTERNAL: ToolCaller = ToolCaller::External;

/// `assert.match(text, pattern)`.
#[macro_export]
macro_rules! assert_matches_re {
    ($text:expr, $pattern:expr) => {{
        let text = &$text;
        let text: &str = text.as_ref();
        assert!(rt::re!($pattern).test(text), "{} does not match {text}", $pattern);
    }};
}

/// A Claude chat `me` of `project` (`<root>/<workspace>/<name>`), in Full access.
pub fn chat_of(project: &str) -> ThreadCaller {
    ThreadCaller {
        thread_id: "me".into(),
        title: "Me".into(),
        project_path: project.into(),
        workspace: project.rsplit('/').nth(1).unwrap_or_default().into(),
        cwd: if project.is_empty() { "/".into() } else { project.into() },
        box_paths: None,
        project_box_id: None,
        agent_id: AgentAdapterId::Claude,
        call_id: "call-1".into(),
        runtime_mode: RuntimeMode::FullAccess,
        planning: false,
        workflow_owned: false,
        exchange: None,
        delivered: None,
    }
}

/// `realpath(mkdtemp(prefix))` with `dirs` in it, gone with the test.
pub struct Root {
    _dir: TempDir,
    pub path: String,
}
impl Root {
    pub fn new(prefix: &str, dirs: &[&str]) -> Self {
        let dir = temp_dir(prefix);
        let path = sync::realpath(dir.path()).unwrap();
        for sub in dirs {
            sync::mkdir(&format!("{path}/{sub}"), MkdirOptions::RECURSIVE).unwrap();
        }
        Self { _dir: dir, path }
    }
    pub fn join(&self, relative: &str) -> String {
        format!("{}/{relative}", self.path)
    }
    /// `writeFile(join(root, relative), data)`; its directory exists.
    pub fn write(&self, relative: &str, data: impl AsRef<[u8]>) {
        sync::write_file(&self.join(relative), data).unwrap();
    }
}

/// `{ status, body }`.
pub fn reply(status: i64, body: impl Serialize) -> DaemonResponse {
    DaemonResponse { status, body: json::to_value(&body) }
}

/// `api.on(…)`, with the method by name.
pub trait Routes {
    fn serve(&self, method: &str, path: &str, status: i64, body: impl Serialize) -> &Self;
    fn serve_fn(&self, method: &str, path: &str, answer: impl Fn(&ResponderCall) -> DaemonResponse + 'static) -> &Self;
}
impl Routes for Rc<FakeDaemonApi> {
    fn serve(&self, method: &str, path: &str, status: i64, body: impl Serialize) -> &Self {
        self.on(DaemonMethod::from_name(method).unwrap(), path, reply(status, body));
        self
    }
    fn serve_fn(&self, method: &str, path: &str, answer: impl Fn(&ResponderCall) -> DaemonResponse + 'static) -> &Self {
        self.on_fn(DaemonMethod::from_name(method).unwrap(), path, move |call| Ok(answer(call)));
        self
    }
}

/// One query parameter of a request.
pub fn query(call: &ResponderCall, key: &str) -> Option<String> {
    call.query.as_ref()?.get(key).cloned()
}

/// `{ approvals: port }`; `None` is TS's `null`: a call that needs a card is refused.
pub fn approvals(port: Option<&Rc<FakeApprovalPort>>) -> ExecutorDeps {
    ExecutorDeps { approvals: Some(port.map(|port| port.clone() as Rc<dyn ApprovalPort>)), ..Default::default() }
}

/// One call through the executor, with a signal nothing aborts.
pub async fn execute(deps: &ExecutorDeps, api: &Rc<FakeDaemonApi>, caller: impl Into<ToolCaller>, name: &str, args: Value) -> CallToolResult {
    let env = CallEnv { caller: caller.into(), api: api.clone() as Rc<dyn DaemonApi>, signal: AbortSignal::never(), principal: None };
    execute_tool_call(deps, ToolCall::new(name, args), env).await
}

/// `result.structuredContent`, null when it has none.
pub fn body(result: &CallToolResult) -> Value {
    result.structured_content.clone().map_or(Value::Null, Value::Object)
}

/// `result.isError === true`.
pub fn is_error(result: &CallToolResult) -> bool {
    result.is_error == Some(true)
}

/// The structured content of a result that is no error.
#[track_caller]
pub fn ok(result: &CallToolResult) -> Value {
    assert_eq!(result.is_error, None, "{}", json::stringify(result));
    body(result)
}

/// The refusal's code, "" for a result that is no error.
pub fn code(result: &CallToolResult) -> String {
    if is_error(result) { text_of(&body(result), "code") } else { String::new() }
}

pub fn message(result: &CallToolResult) -> String {
    text_of(&body(result), "message")
}

/// A string field, "" when it is no string.
pub fn text_of(value: &Value, key: &str) -> String {
    value[key].as_str().unwrap_or_default().to_owned()
}

/// `{ ...value, ...patch }`.
pub fn with(mut value: Value, patch: Value) -> Value {
    json::spread(value.as_object_mut().unwrap(), &patch);
    value
}

pub fn list(value: &Value) -> &[Value] {
    value.as_array().unwrap()
}

/// One field of each entry of a list.
pub fn pluck(entries: &Value, key: &str) -> Vec<String> {
    list(entries).iter().map(|entry| text_of(entry, key)).collect()
}

/// Checks the refusal's code; its message.
#[track_caller]
pub fn refused(result: &CallToolResult, code: &str) -> String {
    assert!(is_error(result), "not refused: {}", json::stringify(result));
    assert_eq!(body(result)["code"], code, "{}", message(result));
    message(result)
}

/// The text of the nth content block.
#[track_caller]
pub fn block_text(result: &CallToolResult, nth: usize) -> String {
    json::to_value(&result.content[nth])["text"].as_str().unwrap().to_owned()
}

/// The requests made, `{method, path, query?, body?}`.
pub fn calls(api: &FakeDaemonApi) -> Vec<Value> {
    let entry = |call: &orq_mcp_3::mcp::testing::Call| {
        let mut entry = json!({ "method": call.method, "path": call.path });
        if let Some(query) = &call.query {
            entry["query"] = json!(query);
        }
        if let Some(body) = &call.body {
            entry["body"] = body.clone();
        }
        entry
    };
    api.calls.borrow().iter().map(entry).collect()
}

/// `api.calls.at(-1)`.
#[track_caller]
pub fn last_call(api: &FakeDaemonApi) -> Value {
    calls(api).pop().expect("a request")
}

/// The nth card opened.
#[track_caller]
pub fn card(port: &FakeApprovalPort, nth: usize) -> ApprovalRequest {
    port.cards.borrow()[nth].clone()
}

pub fn card_count(port: &FakeApprovalPort) -> usize {
    port.cards.borrow().len()
}

/// `Buffer.byteLength(JSON.stringify(value))`.
pub fn bytes(value: &Value) -> usize {
    json::stringify(value).len()
}

/// `tool.run(z.object(tool.input).strict().parse(args), ctx)`: a tool's own run, without the executor.
pub async fn run_tool(tool: &AnyOrquesterTool, api: &Rc<FakeDaemonApi>, caller: ToolCaller, args: Value) -> rt::Result<Value> {
    let args = z::object(tool.input.clone()).strict().parse(&args)?;
    let base = ScopeContext { api: api.clone() as Rc<dyn DaemonApi>, signal: AbortSignal::never(), now: Rc::new(|| 0), caller };
    let result = tool.run(args.as_object().unwrap().clone(), CallContext::new(base, CallTurn::external())).await?;
    Ok(Value::Object(result.as_object().expect("a JSON answer").clone()))
}

/// The code a failed call was refused with.
#[track_caller]
pub fn error_code<T: std::fmt::Debug>(result: rt::Result<T>) -> String {
    result.unwrap_err().code().unwrap_or_default().to_owned()
}
