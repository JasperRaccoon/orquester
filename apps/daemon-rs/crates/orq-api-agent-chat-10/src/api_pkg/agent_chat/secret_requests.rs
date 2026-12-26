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

use serde::{Deserialize, Serialize};
use serde_json::Value;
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

/// `value` with every `request_secret` result's value removed, wherever it sits: an object carrying
/// [`SECRET_REQUEST_RESULT_KEY`] loses [`SECRET_REQUEST_VALUE_KEY`], a string holding such a result as JSON (once or twice
/// serialised) is rewritten without it, and a string that names both keys but does not parse is replaced whole. Fails closed:
/// past the depth bound a value is replaced, never passed through. `Cow::Borrowed` is TS's "same reference": nothing changed.
pub fn strip_secret_request_values(_value: &Value) -> Cow<'_, Value> {
    todo!()
}

/// The `secretRequest` record of a (redacted) result, or `None` when it is not one.
pub fn secret_request_record_of(_value: &Value) -> Option<SecretRequestRecord> {
    todo!()
}

/// A [`SecretRequestSummary`] from untrusted JSON (a bus payload, a list answer), or `None`.
pub fn parse_secret_request_summary(_value: &Value) -> Option<SecretRequestSummary> {
    todo!()
}
