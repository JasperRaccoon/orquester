//! Port of apps/daemon/src/agent-host/adapters/grok/acp/errors.ts
//!
//! ACP client: the JSON-RPC error taxonomy (spec §4.5 Grok, §10). Ported from T3 Code (MIT): `packages/effect-acp/src/errors.ts`.
//!
//! Two rules the captures make load-bearing (`apps/daemon/test/fixtures/grok/13-errors-and-rpcs.ndjson`):
//! - **Never classify by code alone.** Grok answers `-32602 "Invalid params"` for a bad model id AND for an unknown session id,
//!   and `-32603` for a missing transcript file. The `data` field is what distinguishes them, and it is sometimes a string and
//!   sometimes an object.
//! - **`-32601 Method not found` carries no `data`** and never names the offending method, so the caller has to remember what it
//!   sent.
use orq_api_agent_chat_13::api_pkg::agent_chat::{AccountFailureReason, RuntimeErrorClass};
use rt::{Error, ErrorClass, str16};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::borrow::Cow;

/// The type of [`ACP_ERROR_CODES`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AcpErrorCodes {
    pub parse_error: i64,
    pub invalid_request: i64,
    pub method_not_found: i64,
    pub invalid_params: i64,
    pub internal_error: i64,
    /// ACP's own "authentication required" (`ErrorCode` -32000 in the ACP schema). Never produced by CLI 1.0.34 in any capture (a
    /// refused login could not be recorded without logging the account out), kept so a not-logged-in failure the CLI reports in
    /// the protocol's own words is recognised as one.
    pub auth_required: i64,
    /// T3's typed rate-limit code, raised from a `prompt_complete` whose `stopReason` is `rate_limit`. Never produced by CLI
    /// 1.0.34 in any capture; the adapter must still classify it if a later release starts sending it.
    pub rate_limit: i64,
}

/// The JSON-RPC 2.0 reserved codes, plus the one vendor code T3 defines.
pub const ACP_ERROR_CODES: AcpErrorCodes = AcpErrorCodes {
    parse_error: -32700,
    invalid_request: -32600,
    method_not_found: -32601,
    invalid_params: -32602,
    internal_error: -32603,
    auth_required: -32000,
    rate_limit: -32003,
};

/// The wire shape of a JSON-RPC error object.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AcpErrorPayload {
    pub code: i64,
    pub message: String,
    /// Absent is `None`; a `null` is `Some(Value::Null)`.
    #[serde(default, deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

impl AcpErrorPayload {
    /// `{ code, message }`, without `data`.
    pub fn new(code: i64, message: impl Into<String>) -> Self {
        Self { code, message: message.into(), data: None }
    }
}

/// An error the peer answered a request with.
#[derive(Clone, Debug, PartialEq)]
pub struct AcpRpcError {
    pub code: i64,
    /// As it came: `None` when the error had none.
    pub data: Option<Value>,
    /// The method we called, which the agent's message never names.
    pub method: String,
    /// The peer's own `message`, undecorated. The error's message additionally carries the method and the data for a human;
    /// re-sending THAT over the wire produced `"boom: Invalid params (bad)"` plus a duplicated `data` (R4 #15).
    pub wire_message: String,
}

impl AcpRpcError {
    /// `new AcpRpcError(method, payload)`.
    pub fn new(method: impl Into<String>, payload: AcpErrorPayload) -> Self {
        Self { code: payload.code, data: payload.data, method: method.into(), wire_message: payload.message }
    }
    /// The payload, for re-sending an error the other way.
    pub fn to_payload(&self) -> AcpErrorPayload {
        AcpErrorPayload { code: self.code, message: self.wire_message.clone(), data: self.data.clone() }
    }
}

impl ErrorClass for AcpRpcError {
    fn name(&self) -> Cow<'static, str> {
        "AcpRpcError".into()
    }
    fn message(&self) -> String {
        format!("{}: {}{}", self.method, self.wire_message, describe_data(self.data.as_ref()))
    }
    /// `code` is a number, so it is a property here and not [`ErrorClass::code`].
    fn props(&self) -> Map<String, Value> {
        let mut props = Map::new();
        props.insert("code".into(), self.code.into());
        if let Some(data) = &self.data {
            props.insert("data".into(), data.clone());
        }
        props.insert("method".into(), self.method.clone().into());
        props.insert("wireMessage".into(), self.wire_message.clone().into());
        props
    }
    fn own_keys(&self) -> &'static [&'static str] {
        &["code", "data", "method", "wireMessage", "name"]
    }
}

/// The transport died: the child exited, or the pipe closed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AcpTransportClosedError {
    /// The error's message.
    pub reason: String,
    pub detail: Option<String>,
}

impl AcpTransportClosedError {
    /// `new AcpTransportClosedError(reason, detail)`.
    pub fn new(reason: impl Into<String>, detail: Option<String>) -> Self {
        Self { reason: reason.into(), detail }
    }
}

impl ErrorClass for AcpTransportClosedError {
    fn name(&self) -> Cow<'static, str> {
        "AcpTransportClosedError".into()
    }
    fn message(&self) -> String {
        self.reason.clone()
    }
    fn props(&self) -> Map<String, Value> {
        self.detail.iter().map(|detail| ("detail".to_owned(), detail.clone().into())).collect()
    }
    fn own_keys(&self) -> &'static [&'static str] {
        &["detail", "name"]
    }
}

/// A line arrived that is not a JSON-RPC frame. Surfaced, never swallowed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AcpProtocolError {
    pub message: String,
    /// Bounded: a malformed line can be a whole file's worth of bytes.
    pub line: String,
}

impl AcpProtocolError {
    /// `new AcpProtocolError(message, line)`: keeps the line's first 512 characters.
    pub fn new(message: impl Into<String>, line: &str) -> Self {
        let line = if str16::len(line) > 512 { format!("{}…", str16::slice(line, 0, 512)) } else { line.to_owned() };
        Self { message: message.into(), line }
    }
}

impl ErrorClass for AcpProtocolError {
    fn name(&self) -> Cow<'static, str> {
        "AcpProtocolError".into()
    }
    fn message(&self) -> String {
        self.message.clone()
    }
    fn props(&self) -> Map<String, Value> {
        [("line".to_owned(), self.line.clone().into())].into_iter().collect()
    }
}

/// The §4.2 `runtime.error` class for a failure that reached the adapter: `ProviderError`, `TransportError`, `ValidationError`
/// or `Unknown`.
pub fn classify_acp_error(error: &Error) -> RuntimeErrorClass {
    if error.is::<AcpTransportClosedError>() || error.is::<AcpProtocolError>() {
        return RuntimeErrorClass::TransportError;
    }
    match error.downcast_ref::<AcpRpcError>() {
        Some(rpc) if rpc.code == ACP_ERROR_CODES.invalid_params || rpc.code == ACP_ERROR_CODES.invalid_request => RuntimeErrorClass::ValidationError,
        Some(_) => RuntimeErrorClass::ProviderError,
        None => RuntimeErrorClass::Unknown,
    }
}

/// The account failure an RPC error names (workflows §5.4). By its CODE first (T3's typed rate-limit code is a usage limit, ACP's
/// authentication-required code a refused login) and, since CLI 1.0.34 produces neither code in any capture, by the CLI's own
/// wording of a refused login or an exhausted quota on the error's message or data. Only an [`AcpRpcError`] is read this way, the
/// answer to OUR request, never stderr, where a failing MCP server prints its own `AuthRequired` / 401 lines (fixtures README
/// observations 30, 46) that say nothing about the account. Anything else names none.
pub fn acp_failure_reason(error: &Error) -> Option<AccountFailureReason> {
    let error = error.downcast_ref::<AcpRpcError>()?;
    if error.code == ACP_ERROR_CODES.rate_limit {
        return Some(AccountFailureReason::UsageLimit);
    }
    if error.code == ACP_ERROR_CODES.auth_required {
        return Some(AccountFailureReason::Auth);
    }
    let text = format!("{} {}", error.wire_message, data_text(error.data.as_ref()));
    if grok_auth_failure_text(&text) {
        return Some(AccountFailureReason::Auth);
    }
    grok_usage_limit_text(&text).then_some(AccountFailureReason::UsageLimit)
}

/// The Grok CLI's words for a login it cannot use. Not captured (a refused login could not be recorded without logging the account
/// out); what IS known is the CLI's own vocabulary: `grok models` prints "You are not authenticated." with no login (fixtures README
/// observation 35), the probe's advice is `grok login`, the binary names the `authentication_failed` stop reason (observation 50),
/// and the xAI OAuth server answers a revoked or expired refresh with `invalid_grant`.
fn grok_auth_failure_text(text: &str) -> bool {
    rt::re!(r"\bnot (?:authenticated|logged[ -]?in|signed[ -]?in)\b", "i").test(text)
        || rt::re!(r"\bauthentication[ _-]?(?:failed|required|error)\b", "i").test(text)
        || rt::re!(r"\bunauthori[sz]ed\b", "i").test(text)
        || rt::re!(r"\binvalid_grant\b", "i").test(text)
        || rt::re!(r"\b(?:access|refresh|oauth|auth) token (?:has )?(?:expired|been revoked|is (?:invalid|expired|revoked))\b", "i").test(text)
        || rt::re!(r#"\brun [`'"]?grok login\b"#, "i").test(text)
}

/// The words of an exhausted quota on an RPC error: xAI's `…-usage-exhausted` 429 (the model proxy's accepted risk, AGENTS.md), a
/// bare 429 / "too many requests", or a rate / usage limit.
fn grok_usage_limit_text(text: &str) -> bool {
    rt::re!(r"usage[-_ ]exhausted", "i").test(text)
        || rt::re!(r"\b429\b", "").test(text)
        || rt::re!(r"\btoo many requests\b", "i").test(text)
        || rt::re!(r"\b(?:rate|usage)[-_ ]limit(?:ed| reached| exceeded)?\b", "i").test(text)
        || rt::re!(r"\bquota (?:exceeded|exhausted)\b", "i").test(text)
}

fn data_text(data: Option<&Value>) -> String {
    match data {
        Some(Value::String(text)) => text.to_lowercase(),
        Some(data @ (Value::Object(_) | Value::Array(_))) => rt::json::stringify(data).to_lowercase(),
        _ => String::new(),
    }
}

fn describe_data(data: Option<&Value>) -> String {
    match data {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(text)) => format!(" ({text})"),
        Some(data) => format!(" ({})", rt::json::stringify(data)),
    }
}

#[cfg(test)]
#[path = "errors_test.rs"]
mod errors_test;
