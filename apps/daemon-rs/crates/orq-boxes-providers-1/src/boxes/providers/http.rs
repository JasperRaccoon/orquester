//! Port of apps/daemon/src/boxes/providers/http.ts
//!
//! The one HTTP helper every provider adapter uses: JSON requests with a deadline, retries on 429/5xx (honouring
//! `Retry-After`), and errors that carry the provider's own message, never the request's credentials.
//!
//! It calls the global [`rt::fetch`]; tests replace that one ([`rt::fetch::override_fetch`]).
use indexmap::IndexMap;
use orq_boxes_1::boxes::contracts::ProviderCallOptions;
use rt::abort::AbortSignal;
use rt::fetch::{Headers, RequestInit, Response};
use rt::{Error, ErrorClass, Result, json, str16};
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
    fn own_keys(&self) -> &'static [&'static str] {
        &["status", "body", "provider", "name"]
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
    if let Value::String(text) = body
        && !str16::trim(text).is_empty()
    {
        return str16::slice(str16::trim(text), 0, 300).into_owned();
    }
    // `errors[0]` of a string is its first character.
    let first = match body.get("errors") {
        Some(Value::String(text)) => Some(str16::char_at(text, 0)),
        _ => json::get_str(body, &["errors", "0"]).map(str::to_owned),
    };
    let candidates = [
        json::get_str(body, &["error", "message"]),
        json::get_str(body, &["error"]),
        json::get_str(body, &["message"]),
        json::get_str(body, &["detail"]),
        json::get_str(body, &["title"]),
        first.as_deref(),
        json::get_str(body, &["errors", "0", "message"]),
        json::get_str(body, &["errors", "0", "detail"]),
    ];
    for candidate in candidates.into_iter().flatten().map(str16::trim) {
        if !candidate.is_empty() {
            return str16::slice(candidate, 0, 300).into_owned();
        }
    }
    fallback.to_owned()
}

fn retry_delay_ms(attempt: u32, retry_after: Option<&str>) -> i64 {
    if let Some(retry_after) = retry_after {
        let seconds = rt::num::number(retry_after);
        if seconds.is_finite() && seconds >= 0.0 {
            return (seconds * 1000.0).min(MAX_BACKOFF_MS as f64) as i64;
        }
        if let Some(date) = rt::date::parse_ms(retry_after) {
            return (date - rt::time::now_ms()).clamp(0, MAX_BACKOFF_MS);
        }
    }
    500_i64.saturating_mul(2_i64.saturating_pow(attempt)).min(MAX_BACKOFF_MS)
}

/// Resolves after `ms`, or fails with the signal's reason once it aborts.
pub async fn abortable_delay(ms: i64, signal: &AbortSignal) -> Result<()> {
    signal.throw_if_aborted()?;
    match rt::time::timeout(ms, signal.wait()).await {
        Some(reason) => Err(reason),
        None => Ok(()),
    }
}

/// An answer with its whole body: a connection can also fail after the headers came.
async fn fetch_text(url: &str, init: RequestInit) -> Result<(Response, String)> {
    let response = rt::fetch(url, init).await?;
    let text = response.text().await?;
    Ok((response, text))
}

/// Make one provider API call. Retries 429, 5xx and network failures (unless `attempts: Some(1)`), waits honour `Retry-After` and
/// the caller's signal, and a non-OK status fails with [`ProviderHttpError`] and the provider's message.
pub async fn provider_request(provider: &str, request: ProviderRequest, options: &ProviderCallOptions) -> Result<ProviderResponse> {
    let attempts = request.attempts.unwrap_or(DEFAULT_ATTEMPTS).max(1);
    let mut headers = IndexMap::from([("Accept".to_owned(), "application/json".to_owned())]);
    headers.extend(request.headers);
    let body = request.body.map(|body| match body {
        Value::String(text) => text,
        body => {
            headers.entry("Content-Type".to_owned()).or_insert_with(|| "application/json".to_owned());
            json::stringify(&body)
        }
    });

    let mut attempt = 0;
    loop {
        let timeout = AbortSignal::timeout(request.timeout_ms.unwrap_or(DEFAULT_TIMEOUT_MS));
        let init = RequestInit {
            method: Some(request.method.unwrap_or(ProviderMethod::Get).as_str().to_owned()),
            headers: headers.iter().map(|(name, value)| (name.as_str(), value.as_str())).collect::<Vec<_>>().into(),
            body: body.clone().into(),
            signal: Some(AbortSignal::any(&[options.signal.clone(), timeout])),
            ..Default::default()
        };
        let (response, text) = match fetch_text(&request.url, init).await {
            Ok(answer) => answer,
            Err(error) => {
                options.signal.throw_if_aborted()?;
                let message = json::non_empty(Some(error.message())).unwrap_or("network error");
                let last_error = ProviderHttpError::new(provider, 0, format!("{provider}: {message}"), Value::Null);
                if attempt + 1 < attempts {
                    abortable_delay(retry_delay_ms(attempt, None), &options.signal).await?;
                    attempt += 1;
                    continue;
                }
                return Err(last_error.into());
            }
        };

        let data = if text.is_empty() { Value::Null } else { json::parse(&text).unwrap_or(Value::String(text)) };

        let status = response.status();
        if response.ok() || request.ok_statuses.contains(&status) {
            return Ok(ProviderResponse { status, headers: response.headers().clone(), data });
        }

        let retryable = status == 429 || status >= 500;
        if retryable && attempt + 1 < attempts {
            abortable_delay(retry_delay_ms(attempt, response.header("retry-after")), &options.signal).await?;
            attempt += 1;
            continue;
        }
        let message = format!("{provider}: {}", provider_error_message(&data, &format!("HTTP {status}")));
        return Err(ProviderHttpError::new(provider, status, message, data).into());
    }
}

/// `DELETE` one resource; a 404 is fine: it is gone already.
pub async fn provider_delete(provider: &str, url: String, headers: IndexMap<String, String>, options: &ProviderCallOptions) -> Result<()> {
    let request = ProviderRequest { method: Some(ProviderMethod::Delete), url, headers, ok_statuses: vec![404], ..Default::default() };
    provider_request(provider, request, options).await?;
    Ok(())
}

/// [`ProviderHttpError`] with a 401/403: the credentials are wrong or lack permission.
pub fn is_auth_error(error: &Error) -> bool {
    error.downcast_ref::<ProviderHttpError>().is_some_and(|error| error.status == 401 || error.status == 403)
}

/// [`ProviderHttpError`] with a 404: the instance (or resource) no longer exists.
pub fn is_not_found(error: &Error) -> bool {
    error.downcast_ref::<ProviderHttpError>().is_some_and(|error| error.status == 404)
}

/// `orq-<boxId>` → box id; `None` for names Orquester did not create.
pub fn box_id_from_instance_name(name: &str) -> Option<String> {
    rt::re!(r"^orq-([A-Za-z0-9-]{8,64})$").exec(name).map(|found| found.str(1).to_owned())
}

#[cfg(test)]
#[path = "http_test.rs"]
mod http_test;
