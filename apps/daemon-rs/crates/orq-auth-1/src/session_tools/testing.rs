//! Port of apps/daemon/src/session-tools/testing.ts
//!
//! Session tools: TEST-ONLY chat tools. Never in the catalog: the transport's own tests (the route, the agent host's service, each provider's
//! `orquester` server) run them as catalog tools of the chat audience to drive every path (context echo, image content, a handler error, a wait that
//! only cancellation ends), and through THE executor (`mcp/executor.rs`) where a test needs a daemon-side answer ([`execute_test_chat_call`]).
use mcp_sdk::types::CallToolResult;
use orq_config_3::config_pkg::AgentAdapterId;
use orq_contracts_1::mcp::daemon_api_contract::DaemonApi;
use orq_mcp_7::mcp::executor::ToolCall;
use orq_mcp_catalog_1::mcp::catalog::contract::{AnyOrquesterTool, CallContext, NowFn, RunFn, ToolAnnotations, ToolArgs, ToolResultKind, ToolRunResult};
use orq_session_tools_1::session_tools::contract::SessionSecretRequests;
use rt::abort::AbortSignal;
use rt::{Promise, Result};
use serde::de::DeserializeOwned;
use std::future::Future;
use std::rc::Rc;
use zod::ZodRawShape;

/// A 1×1 transparent PNG.
pub const TEST_PNG_BASE64: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNkYAAAAAYAAjCB0C8AAAAASUVORK5CYII=";

/// The instruction block the test tools' "manifest" carries.
pub const TEST_INSTRUCTIONS: &str = "## Orquester\n\nTest tools: call `echo` to see your own context.";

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
    todo!()
}

/// `TEST_CHAT_TOOLS`: `echo`, `wait_for_cancel`, `pixel` and `fail`. Every call on one thread returns the same tools.
pub fn test_chat_tools() -> Rc<[AnyOrquesterTool]> {
    todo!()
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
    todo!()
}
