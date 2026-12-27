//! Port of apps/daemon/src/session-tools/testing.ts
//!
//! Session tools: TEST-ONLY chat tools. Never in the catalog: the transport's own tests (the route, the agent host's service, each provider's
//! `orquester` server) run them as catalog tools of the chat audience to drive every path (context echo, image content, a handler error, a wait that
//! only cancellation ends), and through THE executor (`mcp/executor.rs`) where a test needs a daemon-side answer ([`execute_test_chat_call`]).
use mcp_sdk::types::CallToolResult;
use orq_api_5::api_pkg::ChatImageMimeType;
use orq_api_agent_chat_13::api_pkg::agent_chat::RuntimeMode;
use orq_config_3::config_pkg::AgentAdapterId;
use orq_contracts_1::mcp::daemon_api_contract::DaemonApi;
use orq_mcp_7::mcp::executor::{CallEnv, ExecutorDeps, ToolCall, execute_tool_call};
use orq_mcp_catalog_1::mcp::catalog::contract::{
    AnyOrquesterTool, Audience, CallContext, MUTATING, NowFn, OrquesterTool, READ_ONLY, RunFn, ScopeClaim, ScopeReads, ThreadCaller, Tier,
    ToolAnnotations, ToolArgs, ToolCaller, ToolResultKind, ToolRunResult, ToolSpec, ToolsetId, define_tool,
};
use orq_mcp_1::mcp::errors::ToolError;
use orq_session_tools_1::session_tools::contract::SessionSecretRequests;
use orq_session_tools_1::session_tools::results::{SessionToolImage, image_result, json_result};
use rt::abort::AbortSignal;
use rt::{Promise, Result};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::future::Future;
use std::rc::Rc;
use zod::{ZodRawShape, z};

/// A 1×1 transparent PNG.
pub const TEST_PNG_BASE64: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNkYAAAAAYAAjCB0C8AAAAASUVORK5CYII=";

/// The instruction block the test tools' "manifest" carries.
pub const TEST_INSTRUCTIONS: &str = "## Orquester\n\nTest tools: call `echo` to see your own context.";

/// What a test tool claims: nothing the gate judges.
fn no_claim() -> ScopeClaim {
    ScopeClaim { reads: ScopeReads::None, ..ScopeClaim::default() }
}

/// The calling chat of a test tool's context (the executor always runs these for a chat caller).
fn thread_of(ctx: &CallContext) -> Result<&ThreadCaller> {
    match &ctx.caller {
        ToolCaller::Thread(caller) => Ok(caller),
        ToolCaller::External => Err(ToolError::new("TOOL_NOT_FOUND", "A test tool is a chat tool.").into()),
    }
}

/// What [`test_chat_tool`] takes; a tool of no typed arguments has `A = ToolArgs`.
pub struct TestChatTool<A = ToolArgs> {
    pub name: String,
    /// Default: the name.
    pub title: Option<String>,
    /// Default: `Test tool <name>.`
    pub description: Option<String>,
    pub input: ZodRawShape,
    /// Default: `READ_ONLY`.
    pub annotations: Option<ToolAnnotations>,
    /// Default: `Json`.
    pub result_kind: Option<ToolResultKind>,
    pub secret_result_keys: Vec<String>,
    pub run: RunFn<A>,
}
impl<A: 'static> TestChatTool<A> {
    /// `{ name, input, run }`; the rest are public fields.
    pub fn new<R, RF, O>(name: impl Into<String>, input: ZodRawShape, run: R) -> Self
    where
        R: Fn(A, CallContext) -> RF + 'static,
        RF: Future<Output = Result<O>> + 'static,
        O: Into<ToolRunResult>,
    {
        Self {
            name: name.into(),
            title: None,
            description: None,
            input,
            annotations: None,
            result_kind: None,
            secret_result_keys: vec![],
            run: Rc::new(move |args, ctx| {
                let answer = run(args, ctx);
                Box::pin(async move { Ok(answer.await?.into()) })
            }),
        }
    }
}

/// A chat-only, `core`, Read (or Act, when its annotations say it writes) catalog tool for tests.
pub fn test_chat_tool<A: DeserializeOwned + 'static>(def: TestChatTool<A>) -> AnyOrquesterTool {
    let annotations = def.annotations.unwrap_or(READ_ONLY);
    let tier = if annotations.read_only_hint == Some(true) { Tier::Read } else { Tier::Act };
    let run = def.run;
    let mut tool = OrquesterTool::new(
        ToolSpec {
            title: def.title.unwrap_or_else(|| def.name.clone()),
            description: def.description.unwrap_or_else(|| format!("Test tool {}.", def.name)),
            name: def.name,
            input: def.input,
            audiences: vec![Audience::Chat],
            toolset: ToolsetId::Core,
            tier: tier.into(),
            annotations,
            result_kind: def.result_kind.unwrap_or(ToolResultKind::Json),
        },
        |_: A, _| async { Ok(no_claim()) },
        move |args, ctx| run(args, ctx),
    );
    tool.secret_result_keys = def.secret_result_keys;
    define_tool(tool)
}

#[derive(Deserialize)]
struct EchoArgs {
    text: String,
}

/// `value`, an object.
fn object(value: Value) -> ToolArgs {
    match value {
        Value::Object(object) => object,
        _ => ToolArgs::new(),
    }
}

fn echo() -> AnyOrquesterTool {
    let input = z::shape([("text", z::string().max(1000))]);
    let mut def = TestChatTool::new("echo", input, |args: EchoArgs, ctx| async move {
        let caller = thread_of(&ctx)?;
        Ok(json_result(object(json!({
            "text": args.text,
            "threadId": caller.thread_id,
            "projectPath": caller.project_path,
            "cwd": caller.cwd,
            "agentId": caller.agent_id,
            "callId": caller.call_id,
        }))))
    });
    def.title = Some("Echo".into());
    def.description = Some("Returns the text and the caller's context as the daemon derived it.".into());
    test_chat_tool(def)
}

fn wait_for_cancel() -> AnyOrquesterTool {
    let mut def = TestChatTool::new("wait_for_cancel", ZodRawShape::new(), |_: ToolArgs, ctx| async move {
        ctx.signal.wait().await;
        Ok(json_result(object(json!({ "cancelled": true }))))
    });
    def.title = Some("Wait for cancel".into());
    def.description = Some("Waits until the call is cancelled, then reports it.".into());
    test_chat_tool(def)
}

fn pixel() -> AnyOrquesterTool {
    let mut def = TestChatTool::new("pixel", ZodRawShape::new(), |_: ToolArgs, _| async {
        let image = SessionToolImage { data: TEST_PNG_BASE64.into(), mime_type: ChatImageMimeType::Png };
        Ok(image_result(image, Some(object(json!({ "width": 1, "height": 1 })))))
    });
    def.title = Some("Pixel".into());
    def.description = Some("Returns a 1×1 PNG and its size.".into());
    def.result_kind = Some(ToolResultKind::Image);
    test_chat_tool(def)
}

fn fail() -> AnyOrquesterTool {
    let mut def = TestChatTool::new("fail", ZodRawShape::new(), |_: ToolArgs, _| async {
        Err::<CallToolResult, _>(ToolError::new("CONFLICT", "This tool always fails.").into())
    });
    def.title = Some("Fail".into());
    def.description = Some("Always fails with a coded error.".into());
    def.annotations = Some(MUTATING);
    def.result_kind = Some(ToolResultKind::Text);
    test_chat_tool(def)
}

/// `TEST_CHAT_TOOLS`: `echo`, `wait_for_cancel`, `pixel` and `fail`. Every call on one thread returns the same tools.
pub fn test_chat_tools() -> Rc<[AnyOrquesterTool]> {
    thread_local! {
        static TOOLS: Rc<[AnyOrquesterTool]> = Rc::new([echo(), wait_for_cancel(), pixel(), fail()]);
    }
    TOOLS.with(Rc::clone)
}

/// The caller a test call runs as: a chat in a neutral mode, its context from the test.
#[derive(Clone)]
pub struct TestCallContext {
    pub thread_id: String,
    pub project_path: String,
    pub cwd: String,
    pub agent_id: AgentAdapterId,
    pub call_id: String,
    pub signal: AbortSignal,
    pub api: Rc<dyn DaemonApi>,
    pub secret_requests: Option<Rc<dyn SessionSecretRequests>>,
    pub delivered: Option<Promise<bool>>,
    pub now: NowFn,
}

/// One chat call against `tools` through THE executor, as the daemon's route would run it, with no approval port (a card would be refused) and the
/// caller as given: what a provider's test needs of "the daemon's answer".
pub async fn execute_test_chat_call(tools: &[AnyOrquesterTool], call: ToolCall, ctx: TestCallContext) -> CallToolResult {
    let by_name: HashMap<String, AnyOrquesterTool> = tools.iter().map(|tool| (tool.name.clone(), tool.clone())).collect();
    let caller = ThreadCaller {
        thread_id: ctx.thread_id,
        title: String::new(),
        project_path: ctx.project_path,
        workspace: String::new(),
        cwd: ctx.cwd,
        box_paths: None,
        project_box_id: None,
        agent_id: ctx.agent_id,
        call_id: ctx.call_id,
        runtime_mode: RuntimeMode::ApprovalRequired,
        planning: false,
        workflow_owned: false,
        exchange: None,
        delivered: ctx.delivered,
    };
    let deps = ExecutorDeps {
        lookup: Some(Rc::new(move |name, audience| by_name.get(name).filter(|_| audience == Audience::Chat).cloned())),
        approvals: Some(None),
        secret_requests: ctx.secret_requests,
        now: Some(ctx.now),
        ..ExecutorDeps::default()
    };
    execute_tool_call(&deps, call, CallEnv { caller: ToolCaller::Thread(caller), api: ctx.api, signal: ctx.signal, principal: None }).await
}
