//! Port of apps/daemon/src/boxes/providers/http.ts
//!
//! The one HTTP helper every provider adapter uses: JSON requests with a deadline, retries on 429/5xx (honouring
//! `Retry-After`), and errors that carry the provider's own message, never the request's credentials.
//!
//! It calls the global [`rt::fetch`]; tests replace that one ([`rt::fetch::override_fetch`]).
use indexmap::IndexMap;
use orq_boxes_1::boxes::contracts::ProviderCallOptions;
use rt::fetch::Headers;
use rt::{Error, ErrorClass, Result};
use serde_json::{Map, Value};
use std::borrow::Cow;

/// A provider's error answer, or (status 0) a request that got none.
#[derive(Clone, Debug, PartialEq)]
pub struct ProviderHttpError {
    pub provider: String,
    /// 0: no answer (network error, timeout).
    pub status: u16,
    pub message: String,
    /// The provider's error body, parsed when JSON (credentials never appear in it); `Null` without one.
    pub body: Value,
}
impl ProviderHttpError {
    /// `new ProviderHttpError(provider, status, message, body)`. `message` is the whole text (it starts with the provider).
    pub fn new(provider: &str, status: u16, message: impl Into<String>, body: Value) -> Self {
        Self { provider: provider.to_owned(), status, message: message.into(), body }
    }
}
impl ErrorClass for ProviderHttpError {
    fn name(&self) -> Cow<'static, str> {
        "ProviderHttpError".into()
    }
    fn message(&self) -> String {
        self.message.clone()
    }
    fn props(&self) -> Map<String, Value> {
        Map::from_iter([
            ("provider".to_owned(), self.provider.as_str().into()),
            ("status".to_owned(), self.status.into()),
            ("body".to_owned(), self.body.clone()),
        ])
    }
}

rt::string_enum! {
    /// [`ProviderRequest::method`].
    pub enum ProviderMethod { Get = "GET", Post = "POST", Put = "PUT", Patch = "PATCH", Delete = "DELETE" }
}

/// One provider API call: `ProviderRequest { url, headers, ..Default::default() }` is a GET.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ProviderRequest {
    /// Default: `GET`.
    pub method: Option<ProviderMethod>,
    pub url: String,
    pub headers: IndexMap<String, String>,
    /// Serialized as JSON unless it is a string (sent as is).
    pub body: Option<Value>,
    /// Statuses that are not errors for this call (e.g. 404 on an idempotent delete).
    pub ok_statuses: Vec<u16>,
    /// Per-attempt timeout; default 30 s.
    pub timeout_ms: Option<i64>,
    /// Total attempts on 429/5xx/network errors; default 4. Non-idempotent creates should pass 1.
    pub attempts: Option<u32>,
}

/// An accepted answer. TS only casts `data` to the type its caller expects: it stays the parsed JSON (`Null` for an empty body,
/// a string for one that is not JSON), read field by field.
#[derive(Clone, Debug)]
pub struct ProviderResponse {
    pub status: u16,
    pub headers: Headers,
    pub data: Value,
}

const DEFAULT_TIMEOUT_MS: i64 = 30_000;
const DEFAULT_ATTEMPTS: u32 = 4;
const MAX_BACKOFF_MS: i64 = 20_000;

/// Pull a human message out of the common provider error shapes.
pub fn provider_error_message(body: &Value, fallback: &str) -> String {
    todo!()
}

/// Make one provider API call. Retries 429, 5xx and network failures (unless `attempts: Some(1)`), waits honour `Retry-After` and
/// the caller's signal, and a non-OK status fails with [`ProviderHttpError`] and the provider's message.
pub async fn provider_request(provider: &str, request: ProviderRequest, options: &ProviderCallOptions) -> Result<ProviderResponse> {
    todo!()
}

/// [`ProviderHttpError`] with a 401/403: the credentials are wrong or lack permission.
pub fn is_auth_error(error: &Error) -> bool {
    error.downcast_ref::<ProviderHttpError>().is_some_and(|error| error.status == 401 || error.status == 403)
}

/// `orq-<boxId>` → box id; `None` for names Orquester did not create.
pub fn box_id_from_instance_name(name: &str) -> Option<String> {
    todo!()
}
