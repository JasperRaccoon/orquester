//! Runs this crate's tools directly, without the executor.
use orq_contracts_1::mcp::daemon_api_contract::{DaemonMethod, DaemonResponse};
use orq_mcp_1::mcp::errors::ToolError;
use orq_mcp_3::mcp::testing::FakeDaemonApi;
use orq_mcp_catalog_1::mcp::catalog::contract::{AnyOrquesterTool, CallContext, CallTurn, ScopeContext, ToolCaller};
use rt::abort::AbortController;
use rt::{Result, json};
use serde::Serialize;
use serde_json::Value;
use std::rc::Rc;

pub(super) fn tool(family: Rc<[AnyOrquesterTool]>, name: &str) -> AnyOrquesterTool {
    family.iter().find(|tool| tool.name == name).unwrap().clone()
}

/// `{ ...base, ...over }`.
pub(super) fn with(base: impl Serialize, over: Value) -> Value {
    let mut out = super::object_of(&base);
    super::spread(&mut out, super::object(over));
    out.into()
}

pub(super) fn reply(status: i64, body: Value) -> DaemonResponse {
    DaemonResponse { status, body }
}

pub(super) fn context(api: &Rc<FakeDaemonApi>, now: &str, caller: ToolCaller) -> ScopeContext {
    let now = rt::date::parse(now) as i64;
    ScopeContext { api: api.clone(), signal: AbortController::new().signal(), now: Rc::new(move || now), caller }
}

/// `tool.run(args, ctx)`, the arguments as given.
pub(super) async fn run(tool: &AnyOrquesterTool, args: Value, ctx: ScopeContext) -> Result<Value> {
    let result = tool.run(super::object(args), CallContext::new(ctx, CallTurn::external())).await?;
    Ok(Value::Object(result.as_object().unwrap().clone()))
}

/// The refusal's message; its code is `code`.
#[track_caller]
pub(super) fn refused<T: std::fmt::Debug>(result: Result<T>, code: &str) -> String {
    let error = result.expect_err("the call succeeded");
    let refusal = error.downcast_ref::<ToolError>().unwrap_or_else(|| panic!("not a tool error: {error:?}"));
    assert_eq!(refusal.code, code, "{}", refusal.message);
    refusal.message.clone()
}

pub(super) fn posts(api: &FakeDaemonApi) -> usize {
    api.calls.borrow().iter().filter(|call| call.method == DaemonMethod::Post).count()
}

/// The body of the last call to `path`.
pub(super) fn body_of(api: &FakeDaemonApi, path: &str) -> Value {
    api.calls.borrow().iter().rev().find(|call| call.path == path).and_then(|call| call.body.clone()).unwrap()
}

/// A result's size as `ok()` counts it: its JSON, in UTF-8 bytes.
pub(super) fn bytes(value: &Value) -> usize {
    json::stringify(value).len()
}
