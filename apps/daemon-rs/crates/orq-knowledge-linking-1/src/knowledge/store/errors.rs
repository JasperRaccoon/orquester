//! Port of apps/daemon/src/knowledge/store/errors.ts
use orq_api_5::api_pkg::KnowledgeErrorCode;
use rt::json::{self, Value};
use rt::{Error, ErrorClass, Result};
use serde::de::DeserializeOwned;
use serde_json::{Map, json};
use std::borrow::Cow;
use zod::Schema;

/// The knowledge modules' injected log: only `warn` and `error` are used. `rt::console::console()` by default.
pub use rt::console::Logger as KnowledgeLogger;

/// The status a code answers with unless the refusal names another.
const fn status_of(code: KnowledgeErrorCode) -> u16 {
    match code {
        KnowledgeErrorCode::Disabled
        | KnowledgeErrorCode::NotInstalled
        | KnowledgeErrorCode::CollectionExists
        | KnowledgeErrorCode::GraphExists
        | KnowledgeErrorCode::Busy => 409,
        KnowledgeErrorCode::NotFound => 404,
        KnowledgeErrorCode::Invalid | KnowledgeErrorCode::UnknownCollection | KnowledgeErrorCode::UnknownAccount => 400,
        KnowledgeErrorCode::TooLarge => 413,
        KnowledgeErrorCode::NotAWorker => 403,
        KnowledgeErrorCode::Error => 500,
    }
}

/// A refusal the knowledge routes answer as `{ code, message }` with `status`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KnowledgeError {
    pub code: KnowledgeErrorCode,
    pub message: String,
    pub status: u16,
}
impl KnowledgeError {
    /// `new KnowledgeError(code, message)`: the code's own status.
    pub fn new(code: KnowledgeErrorCode, message: impl Into<String>) -> Self {
        Self::with_status(code, message, status_of(code))
    }
    /// `new KnowledgeError(code, message, status)`.
    pub fn with_status(code: KnowledgeErrorCode, message: impl Into<String>, status: u16) -> Self {
        Self { code, message: message.into(), status }
    }
}
/// A `KNOWLEDGE_INVALID` refusal.
pub fn invalid(message: impl Into<String>) -> Error {
    KnowledgeError::new(KnowledgeErrorCode::Invalid, message).into()
}
/// A `KNOWLEDGE_NOT_FOUND` refusal.
pub fn not_found(message: impl Into<String>) -> Error {
    KnowledgeError::new(KnowledgeErrorCode::NotFound, message).into()
}
impl ErrorClass for KnowledgeError {
    fn name(&self) -> Cow<'static, str> {
        "KnowledgeError".into()
    }
    fn message(&self) -> String {
        self.message.clone()
    }
    fn code(&self) -> Option<String> {
        Some(self.code.as_str().to_owned())
    }
    fn props(&self) -> Map<String, Value> {
        Map::from_iter([("status".to_owned(), self.status.into())])
    }
}

/// A Fastify-level refusal (a body over the route's limit, a body that is not JSON, a media type with no parser) as the contract's
/// [`KnowledgeError`]; `None` for anything else. Fastify's own message can quote the body, so it is never passed on.
pub fn knowledge_framework_error(error: &Error) -> Option<KnowledgeError> {
    let status_code = error.prop("statusCode").and_then(Value::as_f64);
    if error.code() == Some("FST_ERR_CTP_BODY_TOO_LARGE") || status_code == Some(413.0) {
        return Some(KnowledgeError::new(KnowledgeErrorCode::TooLarge, "The request body is too large."));
    }
    if error.code() == Some("FST_ERR_CTP_INVALID_MEDIA_TYPE") || status_code == Some(415.0) {
        return Some(KnowledgeError::new(KnowledgeErrorCode::Invalid, "Send the request body as application/json."));
    }
    if status_code.is_some_and(|status| (400.0..500.0).contains(&status)) {
        return Some(KnowledgeError::new(KnowledgeErrorCode::Invalid, "The request body is not valid JSON."));
    }
    None
}

/// A request's `value` (its body or query; none: `{}`) as `schema` reads it, else the 400 naming the first field that is wrong.
pub fn parse<T: DeserializeOwned>(schema: &Schema, value: Option<Value>, what: &str) -> Result<T> {
    let value = value.filter(|value| !value.is_null()).unwrap_or_else(|| json!({}));
    let parsed = schema.safe_parse(&value).map_err(|error| {
        let issue = error.first();
        let place = issue.filter(|issue| !issue.path.is_empty()).map_or_else(String::new, |issue| format!("{}: ", issue.path_join(".")));
        let message = issue.map_or("invalid", |issue| &issue.message);
        invalid(format!("Invalid {what} — {place}{message}."))
    })?;
    json::from_value(parsed)
}
