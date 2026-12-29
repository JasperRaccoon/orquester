//! Port of apps/daemon/src/mcp/errors.ts
use orq_contracts_1::mcp::daemon_api_contract::{DaemonOutcome, DaemonResponse};
use rt::{ErrorClass, json, str16};
use serde::de::DeserializeOwned;
use serde_json::{Map, Value};
use std::borrow::Cow;

/// Every tool failure. `code` is a daemon code passed through or an MCP-level one.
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

/// `new ToolError(code, message)`, as thrown.
pub fn tool_error(code: &str, message: impl Into<String>) -> rt::Error {
    ToolError::new(code, message).into()
}

/// `new ToolError("INVALID_ARGUMENT", message)`, as thrown.
pub fn invalid(message: impl Into<String>) -> rt::Error {
    tool_error("INVALID_ARGUMENT", message)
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
    fn own_keys(&self) -> &'static [&'static str] {
        &["code", "detail", "name"]
    }
}

/// The code a bare status stands for: the table, else INVALID_ARGUMENT for a 4xx and INTERNAL for the rest.
fn code_for_status(status: i64) -> &'static str {
    match status {
        401 => "UNAUTHORIZED",
        403 => "FORBIDDEN",
        404 => "NOT_FOUND",
        409 => "COMMAND_REJECTED",
        413 => "UPLOAD_TOO_LARGE",
        429 => "TOO_MANY_ATTEMPTS",
        502 | 503 => "HOST_UNAVAILABLE",
        400..=499 => "INVALID_ARGUMENT", // 400 is in the table too
        _ => "INTERNAL",
    }
}

/// A string with something to read in it: an empty or blank one names nothing.
fn readable(value: Option<&Value>) -> Option<&str> {
    value.and_then(Value::as_str).filter(|text| !str16::trim(text).is_empty())
}

/// Fastify's serialisation of an error no route caught: `{statusCode, code?, error: "<status text>", message}`. No daemon route
/// sends that shape on purpose, so its `code` is an errno such as `ENOENT`, not a daemon code.
fn is_uncaught_error(body: &Map<String, Value>) -> bool {
    body.get("statusCode").is_some_and(Value::is_number) && body.get("error").is_some_and(Value::is_string)
}

/// `new ToolError(code, typeof message === "string" ? message : code, detail)`, when `source.code` is a string.
fn deliberate_error(source: &Map<String, Value>) -> Option<ToolError> {
    let code = source.get("code")?.as_str()?;
    let message = source.get("message").and_then(Value::as_str).unwrap_or(code);
    Some(ToolError { code: code.into(), message: message.into(), detail: source.get("detail").cloned() })
}

/// Map a failed daemon response to a [`ToolError`]. A deliberate code passes through: the chat envelope
/// `{error: {code, message, detail?}}` or a route's flat `{code, message}`. A 5xx without one is a crash or an unreachable
/// service whose text can carry a host path or a stack, so it is never echoed: it becomes INTERNAL (HOST_UNAVAILABLE for
/// 502/503). A 4xx `{error: "…"}` or `{message: "…"}` is the route's own validation text and is kept: from Fastify's own shape
/// the `message` (the reason), and its `error` (the status text) only when that message is empty; a blank text is never kept.
/// `fallback`, `(code, message)`, replaces the status-derived error when the body names no code; it never echoes the body either.
pub fn daemon_error(res: &DaemonResponse, fallback: Option<(&str, &str)>) -> ToolError {
    let status = res.status;
    if let Some(body) = res.body.as_object() {
        let env = body.get("error");
        if let Some(error) = env.and_then(Value::as_object).and_then(deliberate_error) {
            return error;
        }
        if !(status >= 500 && is_uncaught_error(body))
            && let Some(error) = deliberate_error(body)
        {
            return error;
        }
        if status < 500 {
            let message = readable(body.get("message"));
            let uncaught = if is_uncaught_error(body) { message } else { None };
            if let Some(text) = uncaught.or(readable(env)).or(message) {
                return ToolError::new(code_for_status(status), text);
            }
        }
    }
    if let Some((code, message)) = fallback {
        return ToolError::new(code, message);
    }
    let code = code_for_status(status);
    match code {
        "INTERNAL" => ToolError::new(code, "The daemon failed handling the request."),
        "HOST_UNAVAILABLE" => {
            ToolError::new(code, format!("The daemon answered {status}: the service behind it is unavailable. Try again shortly."))
        }
        _ => ToolError::new(code, format!("The daemon answered {status}.")),
    }
}

/// The body of a successful response, or a [`ToolError`] for a failed one. TS only casts the body: `T = Value` never fails on a
/// success, and a body that does not read as `T` is a plain `TypeError` (INTERNAL for the agent), never a `ToolError`.
pub fn expect_ok<T: DeserializeOwned>(res: DaemonResponse) -> rt::Result<T> {
    if res.status >= 400 {
        return Err(daemon_error(&res, None).into());
    }
    json::from_value(res.body)
}

/// The value of a daemon operation's outcome, or its refusal as a [`ToolError`] (the daemon's message is written for the agent).
pub fn unwrap<T>(outcome: DaemonOutcome<T>) -> rt::Result<T> {
    outcome.map_err(|refusal| ToolError::new(refusal.code, refusal.message).into())
}

#[cfg(test)]
#[path = "errors_test.rs"]
mod errors_test;
