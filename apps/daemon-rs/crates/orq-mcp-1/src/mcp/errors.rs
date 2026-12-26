//! Port of apps/daemon/src/mcp/errors.ts
use orq_contracts_1::mcp::daemon_api_contract::DaemonResponse;
use rt::ErrorClass;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value};
use std::borrow::Cow;

/// Every tool failure. `code` is a daemon code passed through or an MCP-level one (spec §4.5).
/// Thrown with `Err(ToolError::new(..).into())`; `err.downcast_ref::<ToolError>()` is `err instanceof ToolError`.
#[derive(Clone, Debug, PartialEq)]
pub struct ToolError {
    pub code: String,
    pub message: String,
    /// `None` is TS's `undefined`; `Some(Value::Null)` is a `null`.
    pub detail: Option<Value>,
}

impl ToolError {
    /// `new ToolError(code, message)`.
    pub fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self { code: code.into(), message: message.into(), detail: None }
    }
    /// `new ToolError(code, message, detail)`; pass on another error's detail through the field.
    pub fn with_detail(code: impl Into<String>, message: impl Into<String>, detail: impl Into<Value>) -> Self {
        Self { code: code.into(), message: message.into(), detail: Some(detail.into()) }
    }
}

impl ErrorClass for ToolError {
    fn name(&self) -> Cow<'static, str> {
        "ToolError".into()
    }
    fn message(&self) -> String {
        self.message.clone()
    }
    fn code(&self) -> Option<String> {
        Some(self.code.clone())
    }
    fn props(&self) -> Map<String, Value> {
        Map::from_iter(self.detail.iter().map(|detail| ("detail".to_string(), detail.clone())))
    }
}

/// Map a failed daemon response to a [`ToolError`] (spec §4.5). A deliberate code passes through: the chat envelope
/// `{error: {code, message, detail?}}` or a route's flat `{code, message}`. A 5xx without one is a crash or an unreachable
/// service whose text can carry a host path or a stack, so it is never echoed: it becomes INTERNAL (HOST_UNAVAILABLE for
/// 502/503). A 4xx `{error: "…"}` or `{message: "…"}` is the route's own validation text and is kept: from Fastify's own shape
/// the `message` (the reason), and its `error` (the status text) only when that message is empty; a blank text is never kept.
/// `fallback`, `(code, message)`, replaces the status-derived error when the body names no code; it never echoes the body either.
pub fn daemon_error(res: &DaemonResponse, fallback: Option<(&str, &str)>) -> ToolError {
    todo!()
}

/// The body of a successful response, or a [`ToolError`] for a failed one. TS only casts the body: `T = Value` never fails on a
/// success, and a body that does not read as `T` is a plain `TypeError` (INTERNAL for the agent), never a `ToolError`.
pub fn expect_ok<T: DeserializeOwned>(res: DaemonResponse) -> rt::Result<T> {
    todo!()
}
