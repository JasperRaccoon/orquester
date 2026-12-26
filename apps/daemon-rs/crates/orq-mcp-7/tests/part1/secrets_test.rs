//! Port of apps/daemon/src/mcp/tools/secrets.test.ts
//!
//! `request_secret` as the catalog serves it (unified MCP design 2026-10-15 §4 row 44, §12.5; design 2026-10-14 §5 "Secrets"), run through
//! THE executor as a chat caller: strict arguments, each outcome's result, the value only in a provided answer's result (and named for the
//! host's masking), the waiting call's signal and delivery promise handed to the port.
use crate::support::*;
use mcp_sdk::types::CallToolResult;
use orq_agent_host_session_tools_2::agent_host::session_tools::secret_values_of;
use orq_api_agent_chat_13::api_pkg::agent_chat::RuntimeMode;
use orq_config_3::config_pkg::AgentAdapterId;
use orq_mcp_3::mcp::testing::FakeDaemonApi;
use orq_mcp_7::mcp::executor::{CallEnv, ExecutorDeps, ToolCall, execute_tool_call};
use orq_mcp_catalog_1::mcp::catalog::contract::{ThreadCaller, ToolCaller};
use orq_mcp_tools_4::mcp::tools::secrets::secrets_family;
use orq_session_tools_1::session_tools::contract::{SessionSecretRequestInput, SessionSecretRequestResult, SessionSecretRequests};
use rt::abort::{AbortController, AbortSignal};
use rt::{Promise, json};
use serde_json::{Value, json};
use std::cell::RefCell;
use std::rc::Rc;

const VALUE: &str = "tok_live_0123456789";

struct Asked {
    thread_id: String,
    input: SessionSecretRequestInput,
    signal: AbortSignal,
    delivered: Option<Promise<bool>>,
}
/// A port that answers every request with `answer`, recording what was asked.
struct Port {
    answer: SessionSecretRequestResult,
    asked: RefCell<Vec<Asked>>,
}
impl SessionSecretRequests for Port {
    fn request(
        &self,
        thread_id: &str,
        input: SessionSecretRequestInput,
        signal: AbortSignal,
        delivered: Option<Promise<bool>>,
    ) -> Promise<SessionSecretRequestResult> {
        self.asked.borrow_mut().push(Asked { thread_id: thread_id.into(), input, signal, delivered });
        Promise::resolved(self.answer.clone())
    }
}
impl Port {
    fn answering(answer: SessionSecretRequestResult) -> Rc<Self> {
        Rc::new(Self { answer, asked: RefCell::default() })
    }
    fn providing() -> Rc<Self> {
        Self::answering(SessionSecretRequestResult::Provided { value: VALUE.into() })
    }
    fn asked(&self) -> usize {
        self.asked.borrow().len()
    }
}

fn chat() -> ThreadCaller {
    ThreadCaller {
        thread_id: "thread-7".into(),
        title: "Deploy".into(),
        cwd: "/work/p".into(),
        agent_id: AgentAdapterId::Codex,
        runtime_mode: RuntimeMode::ApprovalRequired,
        ..chat_of("")
    }
}

async fn call_with(args: Value, port: Option<&Rc<Port>>, caller: impl Into<ToolCaller>, signal: AbortSignal) -> CallToolResult {
    let deps = ExecutorDeps { secret_requests: port.map(|port| port.clone() as Rc<dyn SessionSecretRequests>), ..approvals(None) };
    // It never asks the daemon anything.
    let env = CallEnv { caller: caller.into(), api: FakeDaemonApi::new(), signal, principal: None };
    execute_tool_call(&deps, ToolCall::new("request_secret", args), env).await
}
async fn call(args: Value, port: Option<&Rc<Port>>) -> CallToolResult {
    call_with(args, port, chat(), AbortSignal::never()).await
}
/// What the agent reads: the text block.
fn text_json(result: &CallToolResult) -> Value {
    json::parse(&block_text(result, 0)).unwrap()
}
fn secret_values(result: &CallToolResult) -> Vec<String> {
    let family = secrets_family();
    secret_values_of(&family.iter().find(|tool| tool.name == "request_secret").unwrap().secret_result_keys, result)
}

/// asks as the calling chat and returns the value to this call
#[rt::test]
async fn asks_as_the_calling_chat() {
    let port = Port::providing();
    let controller = AbortController::new();
    let delivered = Promise::resolved(true);
    let caller = ThreadCaller { delivered: Some(delivered.clone()), ..chat() };
    let result = call_with(json!({ "name": " API_KEY ", "prompt": "Paste it.", "purpose": "Deploy" }), Some(&port), caller, controller.signal()).await;
    ok(&result);
    {
        let asked = port.asked.borrow();
        assert_eq!(asked.len(), 1);
        assert_eq!(asked[0].thread_id, "thread-7");
        let input = SessionSecretRequestInput { name: "API_KEY".into(), prompt: "Paste it.".into(), purpose: Some("Deploy".into()) };
        assert_eq!(asked[0].input, input);
        // The call's own signal: a cancelled call closes the card.
        assert!(!asked[0].signal.aborted());
        controller.abort();
        assert!(asked[0].signal.aborted());
        assert!(asked[0].delivered.as_ref().unwrap().ptr_eq(&delivered), "the delivery promise: an undelivered value is reported truthfully");
    }
    let read = text_json(&result);
    assert_eq!(read["secretRequest"], json!({ "name": "API_KEY", "purpose": "Deploy", "outcome": "provided" }));
    assert_eq!(read["value"], VALUE);
    assert_eq!(body(&result)["value"], VALUE);
    // The host learns which field is the secret from the definition.
    assert_eq!(secret_values(&result), [VALUE]);
}

/// every other outcome carries the record and no value
#[rt::test]
async fn every_other_outcome_carries_no_value() {
    for outcome in [SessionSecretRequestResult::Declined, SessionSecretRequestResult::Cancelled, SessionSecretRequestResult::TimedOut] {
        let name = outcome.outcome();
        let result = call(json!({ "name": "K", "prompt": "P", "purpose": "" }), Some(&Port::answering(outcome))).await;
        let read = text_json(&result);
        assert_eq!(read["secretRequest"], json!({ "name": "K", "outcome": name }));
        assert_eq!(read.get("value"), None);
        assert!(secret_values(&result).is_empty());
    }
}

/// refuses arguments it does not know, and an empty prompt
#[rt::test]
async fn refuses_unknown_arguments_and_an_empty_prompt() {
    let port = Port::answering(SessionSecretRequestResult::Declined);
    for args in [
        json!({ "name": "K", "prompt": "P", "threadId": "someone-else" }),
        json!({ "name": "K" }),
        json!({ "name": "", "prompt": "P" }),
        json!({ "name": "K".repeat(81), "prompt": "P" }),
        json!({ "name": "K", "prompt": "   " }),
    ] {
        refused(&call(args, Some(&port)).await, "INVALID_ARGUMENT");
    }
    assert_eq!(port.asked(), 0);
}

/// answers UNAVAILABLE where the daemon wires no secret requests, and a cancelled call never asks
#[rt::test]
async fn unavailable_and_cancelled() {
    let args = || json!({ "name": "K", "prompt": "P" });
    refused(&call(args(), None).await, "UNAVAILABLE");
    let (port, aborted) = (Port::providing(), AbortController::new());
    aborted.abort();
    refused(&call_with(args(), Some(&port), chat(), aborted.signal()).await, "CANCELLED");
    assert_eq!(port.asked(), 0);
}

/// works while planning and for a workflow-owned chat (no approval card involved); never for an external caller
#[rt::test]
async fn works_while_planning_and_in_a_workflow() {
    let args = || json!({ "name": "K", "prompt": "P" });
    for caller in [ThreadCaller { planning: true, ..chat() }, ThreadCaller { workflow_owned: true, ..chat() }] {
        let port = Port::answering(SessionSecretRequestResult::Declined);
        ok(&call_with(args(), Some(&port), caller, AbortSignal::never()).await);
        assert_eq!(port.asked(), 1);
    }
    let port = Port::providing();
    refused(&call_with(args(), Some(&port), EXTERNAL, AbortSignal::never()).await, "TOOL_NOT_FOUND");
    assert_eq!(port.asked(), 0);
}
