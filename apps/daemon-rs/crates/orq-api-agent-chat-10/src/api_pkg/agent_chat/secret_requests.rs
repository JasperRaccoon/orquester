//! Port of packages/api/src/agent-chat/secret-requests.ts
//!
//! Secrets an agent asks the user for (`request_secret`, design `2026-10-14-agent-visuals-and-session-tools-design.md` §5
//! "Secrets").
//!
//! Where the value goes. The user types it into a private card in the thread (`POST …/secret-requests/:requestId`,
//! daemon-owned, never proxied to the agent host). The daemon keeps it in memory only, hands it to the ONE waiting
//! `request_secret` call and forgets it. That call's result is the only response that carries it. The provider then records
//! the result in its own conversation, and the agent host ingests that record, so the host strips the value from every frame
//! it persists, twice over:
//! - **by value**: the host remembers the values it handed to a thread (in memory, for the thread's life in that host process)
//!   and masks every occurrence in that thread's runtime events and raw frames, so an agent that later echoes the secret in a
//!   command or a message is masked too;
//! - **by shape** ([`strip_secret_request_values`]): the result carries the value beside a [`SECRET_REQUEST_RESULT_KEY`]
//!   object, and any record of it, as an object or as JSON text, loses the value wherever it sits. This one needs no memory,
//!   so it also holds after a host restart.
//!
//! What stays: the request's name, purpose and outcome (the card's persisted record, the tool row's `secretRequest`
//! reference).

use rt::{json, str16};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::borrow::Cow;

/// The session tool's bare name.
pub const SECRET_REQUEST_TOOL_NAME: &str = "request_secret";

/// The key of the result object that describes the request (and survives redaction).
pub const SECRET_REQUEST_RESULT_KEY: &str = "secretRequest";

/// The key of the result field that carries the value (and never survives redaction).
pub const SECRET_REQUEST_VALUE_KEY: &str = "value";

/// What stands where a secret value was.
pub const SECRET_REDACTED_TEXT: &str = "[secret redacted]";

/// A request's name, at most (UTF-16 units, as every `…_MAX_CHARS` here).
pub const SECRET_REQUEST_NAME_MAX_CHARS: usize = 80;
/// A request's prompt, at most.
pub const SECRET_REQUEST_PROMPT_MAX_CHARS: usize = 500;
/// A request's purpose, at most.
pub const SECRET_REQUEST_PURPOSE_MAX_CHARS: usize = 500;
/// 8 Ki chars: even fully JSON-escaped, the result stays under the 60 000-byte result cap.
pub const SECRET_VALUE_MAX_CHARS: usize = 8 * 1024;

/// How long a card waits for the user before the call ends `timed_out` (T3's default wait).
pub const SECRET_REQUEST_TIMEOUT_MS: i64 = 10 * 60 * 1000;

rt::string_enum! {
    /// How a request ended.
    pub enum SecretRequestOutcome {
        Provided = "provided",
        Declined = "declined",
        Cancelled = "cancelled",
        TimedOut = "timed_out",
    }
}

/// A pending request as every client sees it: never a value.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SecretRequestSummary {
    pub request_id: String,
    /// The chat session (= thread) that asked.
    pub session_id: String,
    /// What is asked for, the card's title (e.g. `GITHUB_TOKEN`).
    pub name: String,
    /// What the agent tells the user.
    pub prompt: String,
    /// What the value will be used for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub purpose: Option<String>,
    pub created_at: String,
}

/// `GET /api/sessions/:id/secret-requests`: the thread's pending requests, oldest first.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SecretRequestListResponse {
    pub requests: Vec<SecretRequestSummary>,
}

/// `POST /api/sessions/:id/secret-requests/:requestId`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "answer", rename_all = "lowercase")]
pub enum SecretRequestAnswerRequest {
    Provide { value: String },
    Decline,
}

rt::string_enum! {
    /// What an answer came to ([`SecretRequestAnswerResponse`]).
    pub enum SecretRequestAnswerOutcome {
        Provided = "provided",
        Declined = "declined",
        /// The waiting call received the value, but its result had not left the daemon in time: the agent may not have
        /// received it.
        Unconfirmed = "unconfirmed",
    }
}

/// The answer's response: the outcome only, never the value.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SecretRequestAnswerResponse {
    /// Always `true`.
    pub ok: bool,
    pub outcome: SecretRequestAnswerOutcome,
}

rt::string_enum! {
    /// The answer route's refusals.
    pub enum SecretRequestErrorCode {
        ThreadNotFound = "THREAD_NOT_FOUND",
        SecretRequestNotFound = "SECRET_REQUEST_NOT_FOUND",
        /// 409: the agent stopped waiting between the answer and its result leaving the daemon; nothing was sent.
        SecretNotDelivered = "SECRET_NOT_DELIVERED",
        InvalidArgument = "INVALID_ARGUMENT",
    }
}

/// [`SecretRequestErrorEnvelope::error`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SecretRequestErrorBody {
    pub code: SecretRequestErrorCode,
    pub message: String,
}

/// A refusal's body: the agent-chat error envelope's shape. Never quotes the request body.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SecretRequestErrorEnvelope {
    pub error: SecretRequestErrorBody,
}

/// The bus event a request opening or closing publishes on the `sessions` channel.
pub const SECRET_REQUEST_EVENT_TYPE: &str = "agentChat.secretRequest";

/// The payload of [`SECRET_REQUEST_EVENT_TYPE`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentChatSecretRequestEventPayload {
    /// Session id (= thread id).
    pub id: String,
    pub request: SecretRequestSummary,
    pub open: bool,
    /// How it ended; only on `open: false`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome: Option<SecretRequestOutcome>,
}

/// What the redacted result keeps (the tool row's `secretRequest` reference).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SecretRequestRecord {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub purpose: Option<String>,
    pub outcome: SecretRequestOutcome,
}

/// True for a result object of `request_secret` (with or without its value).
fn is_secret_request_result(value: &Map<String, Value>) -> bool {
    value.get(SECRET_REQUEST_RESULT_KEY).is_some_and(Value::is_object)
}

/// Whether a string structurally looks like it holds a result: the `"secretRequest"` KEY with an object value, in any
/// escaping: quoted, or `\"`-escaped any number of times (JSON inside a JSON string). Prose or source code that merely
/// mentions the words (`{ secretRequest: record, value }`) does not match and is left alone.
fn may_hold_result(text: &str) -> bool {
    text.contains(SECRET_REQUEST_RESULT_KEY) && rt::re!(r#"\\*"secretRequest\\*"\s*:\s*\{"#).test(text)
}

/// The stripped text; `None` when it stays as it is.
fn strip_string(text: &str, depth: usize) -> Option<String> {
    if !may_hold_result(text) {
        return None;
    }
    let trimmed = str16::trim(text);
    if trimmed.starts_with(['[', '{', '"'])
        && let Ok(parsed) = json::parse(trimmed)
    {
        // A JSON string holding JSON (a content array serialised twice) is unwrapped and stripped in turn; an object or
        // array is walked.
        return strip(&parsed, depth + 1).map(|stripped| json::stringify(&stripped));
    }
    // A result's shape in text that does not parse (a provider's cut, a prefix, a different serialisation): nothing in it
    // can be trusted to be value-free, so none of it is kept.
    Some(SECRET_REDACTED_TEXT.to_owned())
}

/// `value` with every `request_secret` result's value removed, wherever it sits: an object carrying
/// [`SECRET_REQUEST_RESULT_KEY`] loses [`SECRET_REQUEST_VALUE_KEY`], a string holding such a result as JSON (once or twice
/// serialised) is rewritten without it, and a string that names both keys but does not parse is replaced whole. Fails closed:
/// past the depth bound a value is replaced, never passed through. `Cow::Borrowed` is TS's "same reference": nothing changed.
pub fn strip_secret_request_values(value: &Value) -> Cow<'_, Value> {
    strip(value, 0).map_or(Cow::Borrowed(value), Cow::Owned)
}

const MAX_DEPTH: usize = 64;

/// The stripped value; `None` when it stays as it is.
fn strip(value: &Value, depth: usize) -> Option<Value> {
    if depth > MAX_DEPTH {
        // Unwalked means unchecked: replace it rather than keep it.
        return match value {
            Value::String(text) if text == SECRET_REDACTED_TEXT => None,
            Value::String(_) | Value::Array(_) | Value::Object(_) => Some(SECRET_REDACTED_TEXT.into()),
            _ => None,
        };
    }
    match value {
        Value::String(text) => strip_string(text, depth).map(Value::String),
        Value::Array(entries) => {
            let mut out: Option<Vec<Value>> = None;
            for (index, entry) in entries.iter().enumerate() {
                if let Some(next) = strip(entry, depth + 1) {
                    out.get_or_insert_with(|| entries.clone())[index] = next;
                }
            }
            out.map(Value::Array)
        }
        Value::Object(record) => {
            let mut out: Option<Map<String, Value>> = None;
            let holds_value = is_secret_request_result(record) && record.contains_key(SECRET_REQUEST_VALUE_KEY);
            if holds_value {
                json::delete(out.insert(record.clone()), SECRET_REQUEST_VALUE_KEY);
            }
            for (key, entry) in record {
                if holds_value && key == SECRET_REQUEST_VALUE_KEY {
                    continue;
                }
                if let Some(next) = strip(entry, depth + 1) {
                    out.get_or_insert_with(|| record.clone()).insert(key.clone(), next);
                }
            }
            out.map(Value::Object)
        }
        _ => None,
    }
}

/// The `secretRequest` record of a (redacted) result, or `None` when it is not one.
pub fn secret_request_record_of(value: &Value) -> Option<SecretRequestRecord> {
    let text = |key: &str| value.as_object()?.get(key)?.as_str();
    Some(SecretRequestRecord {
        name: text("name")?.to_owned(),
        purpose: json::non_empty(text("purpose")).map(str::to_owned),
        outcome: SecretRequestOutcome::from_name(text("outcome")?)?,
    })
}

/// A [`SecretRequestSummary`] from untrusted JSON (a bus payload, a list answer), or `None`.
pub fn parse_secret_request_summary(value: &Value) -> Option<SecretRequestSummary> {
    let text = |key: &str| value.as_object()?.get(key)?.as_str();
    Some(SecretRequestSummary {
        request_id: json::non_empty(text("requestId"))?.to_owned(),
        session_id: json::non_empty(text("sessionId"))?.to_owned(),
        name: text("name")?.to_owned(),
        prompt: text("prompt")?.to_owned(),
        purpose: json::non_empty(text("purpose")).map(str::to_owned),
        created_at: text("createdAt")?.to_owned(),
    })
}

#[cfg(test)]
#[path = "secret_requests_test.rs"]
mod secret_requests_test;
