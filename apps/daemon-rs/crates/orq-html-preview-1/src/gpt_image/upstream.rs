//! Port of apps/daemon/src/gpt-image/upstream.ts
//!
//! The ChatGPT image endpoint Codex itself calls (design `docs/superpowers/specs/2026-11-10-gpt-image-plugin-design.md` §4; captures and findings in
//! `apps/daemon/src/gpt-image/fixtures/README.md`): building a request, classifying an answer, and one call with retries.
//!
//! - `POST https://chatgpt.com/backend-api/codex/images/generations` without reference images, `…/images/edits` with 1–5
//!   (`images: [{image_url: "data:…;base64,…"}]`).
//! - Body: `{prompt, model: "gpt-image-2", background, quality: "auto", size: "auto"}`. The spike found `size` and `quality` are not honored, so they are
//!   always `auto` (as Codex sends them).
//! - Answer: `{data: [{b64_json, generation_id}], background, output_format, quality, size, usage}`.
//!
//! Retried (with backoff, honoring `Retry-After`): a 429 that is not a usage limit, a 5xx, a network failure before an answer. Never retried: a usage
//! limit, a plan refusal, a safety refusal, a 401, any other 4xx, and a 200 whose body broke off (the image was made and counted against the plan).
//! Nothing here logs or returns a token or an account id.
use super::tool_port::GptImageToolImage;
use indexmap::IndexMap;
use rt::abort::AbortSignal;
use rt::console::Logger;
use rt::fetch::{FetchFn, Headers, RequestInit, Response};
use rt::http::HttpHeaders;
use rt::stream::Bytes;
use rt::{Error, ErrorClass, LocalBoxFuture, Result, base64, date, json, num, re, str16};
use serde_json::{Map, Value, json};
use std::borrow::Cow;
use std::rc::Rc;

pub const GPT_IMAGE_MODEL: &str = "gpt-image-2";
pub const CHATGPT_IMAGES_URL: &str = "https://chatgpt.com/backend-api/codex/images";
/// Codex's own `originator` (it sends the same value to this endpoint).
const ORIGINATOR: &str = "codex_cli_rs";
/// At most this many attempts of one call (the first plus retries).
pub const MAX_ATTEMPTS: i64 = 3;
const BASE_BACKOFF_MS: i64 = 1_000;
/// A `Retry-After` above this is not waited for: the call fails as unavailable instead.
const MAX_RETRY_AFTER_MS: i64 = 30_000;
/// An answer larger than this is no image this endpoint sends (a 1536×1024 PNG is ~2 MB of base64).
const MAX_RESPONSE_BYTES: usize = 64 * 1024 * 1024;
/// How much of a refusal's body is read to classify it.
const MAX_ERROR_BODY_BYTES: usize = 64 * 1024;
/// Upstream refusal text is clipped to this many characters (UTF-16 units) before it reaches the agent.
const MAX_REFUSAL_CHARS: usize = 300;

/// One request.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ImageRequestInput {
    pub prompt: String,
    /// 0–5 reference images; any switches the call to the edits endpoint.
    pub images: Vec<GptImageToolImage>,
    pub transparent: bool,
}

/// The account a request goes out with. No `Debug`: it holds a token.
#[derive(Clone, PartialEq, Eq)]
pub struct UpstreamCredentials {
    pub access_token: String,
    /// The ChatGPT workspace (`ChatGPT-Account-Id`); the spike found it optional for a one-workspace login.
    pub chatgpt_account_id: Option<String>,
}

/// The image an answer holds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UpstreamImage {
    pub bytes: Bytes,
    pub revised_prompt: Option<String>,
    /// What the endpoint says it made: `transparent` / `opaque`.
    pub background: Option<String>,
    pub output_format: Option<String>,
}

/// What a failed request means.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UpstreamFailure {
    /// `resets_at` is unix ms.
    Quota { resets_at: Option<i64> },
    FreePlan,
    Auth,
    Safety { message: String },
    Invalid { message: String },
    /// `status` is `None` for a network failure.
    Transient { status: Option<i64>, retry_after_ms: Option<i64> },
    Unexpected { status: i64 },
}
impl UpstreamFailure {
    /// TS `failure.kind`.
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Quota { .. } => "quota",
            Self::FreePlan => "free-plan",
            Self::Auth => "auth",
            Self::Safety { .. } => "safety",
            Self::Invalid { .. } => "invalid",
            Self::Transient { .. } => "transient",
            Self::Unexpected { .. } => "unexpected",
        }
    }
}

/// What [`post_image_request`] fails with.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UpstreamError {
    pub failure: UpstreamFailure,
}
impl UpstreamError {
    pub fn new(failure: UpstreamFailure) -> Self {
        Self { failure }
    }
}
impl ErrorClass for UpstreamError {
    fn name(&self) -> Cow<'static, str> {
        "UpstreamError".into()
    }
    fn message(&self) -> String {
        format!("chatgpt images: {}", self.failure.kind())
    }
    fn props(&self) -> Map<String, Value> {
        let mut failure = json!({ "kind": self.failure.kind() });
        match &self.failure {
            UpstreamFailure::Quota { resets_at } => failure["resetsAt"] = json!(resets_at),
            UpstreamFailure::FreePlan | UpstreamFailure::Auth => {}
            UpstreamFailure::Safety { message } | UpstreamFailure::Invalid { message } => failure["message"] = json!(message),
            UpstreamFailure::Transient { status, retry_after_ms } => {
                failure["status"] = json!(status);
                failure["retryAfterMs"] = json!(retry_after_ms);
            }
            UpstreamFailure::Unexpected { status } => failure["status"] = json!(status),
        }
        Map::from_iter([("failure".to_owned(), failure)])
    }
}

/// [`build_image_request`]'s answer.
#[derive(Clone, Debug, PartialEq)]
pub struct ImageRequest {
    pub url: String,
    pub body: Map<String, Value>,
}

/// The endpoint and JSON body for one request.
pub fn build_image_request(input: &ImageRequestInput) -> ImageRequest {
    let mut body = Map::from_iter([
        ("prompt".to_owned(), input.prompt.as_str().into()),
        ("model".to_owned(), GPT_IMAGE_MODEL.into()),
        ("background".to_owned(), if input.transparent { "transparent" } else { "opaque" }.into()),
        ("quality".to_owned(), "auto".into()),
        ("size".to_owned(), "auto".into()),
    ]);
    if input.images.is_empty() {
        return ImageRequest { url: format!("{CHATGPT_IMAGES_URL}/generations"), body };
    }
    let data_url = |image: &GptImageToolImage| format!("data:{};base64,{}", image.mime_type.as_str(), base64::encode(&image.bytes));
    body.insert("images".to_owned(), input.images.iter().map(|image| json!({ "image_url": data_url(image) })).collect());
    ImageRequest { url: format!("{CHATGPT_IMAGES_URL}/edits"), body }
}

/// The request headers: the bearer, the workspace, Codex's originator.
pub fn request_headers(credentials: &UpstreamCredentials) -> IndexMap<String, String> {
    let mut headers = IndexMap::from([("Authorization".to_owned(), format!("Bearer {}", credentials.access_token))]);
    if let Some(id) = credentials.chatgpt_account_id.as_ref().filter(|id| !id.is_empty()) {
        headers.insert("ChatGPT-Account-Id".to_owned(), id.clone());
    }
    headers.insert("originator".to_owned(), ORIGINATOR.to_owned());
    headers.insert("Content-Type".to_owned(), "application/json".to_owned());
    headers.insert("Accept".to_owned(), "application/json".to_owned());
    headers
}

/// `None` when nothing is left.
fn clip(text: &str) -> Option<String> {
    let line = re!(r"[\u0000-\u001f\u007f\s]+", "g").replace(text, " ");
    let line = str16::trim(&line);
    if line.is_empty() {
        return None;
    }
    if str16::len(line) > MAX_REFUSAL_CHARS {
        return Some(format!("{}…", str16::slice(line, 0, MAX_REFUSAL_CHARS as i64 - 1)));
    }
    Some(line.to_owned())
}

/// The image an answer holds, or `None` when it is not the documented shape. `Value::Null` for a body that is not JSON.
pub fn parse_image_response(json: &Value) -> Option<UpstreamImage> {
    let record = json.as_object()?;
    let first = record.get("data")?.as_array()?.first()?.as_object()?;
    let bytes = base64::decode(first.get("b64_json")?.as_str().filter(|data| !data.is_empty())?);
    if bytes.is_empty() {
        return None;
    }
    let text = |record: &Map<String, Value>, key: &str| record.get(key).and_then(Value::as_str).map(str::to_owned);
    let revised = text(first, "revised_prompt").or_else(|| text(record, "revised_prompt"));
    Some(UpstreamImage {
        bytes: bytes.into(),
        revised_prompt: revised.map(|prompt| str16::trim(&prompt).to_owned()).filter(|prompt| !prompt.is_empty()),
        background: text(record, "background"),
        output_format: text(record, "output_format"),
    })
}

/// The header's text, `None` for one that is absent or blank.
fn header_text<'h>(headers: &'h Headers, name: &str) -> Option<&'h str> {
    headers.get(name).filter(|raw| !str16::trim(raw).is_empty())
}

fn header_number(headers: &Headers, name: &str) -> Option<f64> {
    Some(num::number(header_text(headers, name)?)).filter(|value| value.is_finite())
}

/// `Retry-After` in ms (seconds or an HTTP date), or `None`. `now` is unix ms. A part of a millisecond counts as one, so a wait just past the longest one
/// allowed is still past it.
pub fn retry_after_ms(headers: &Headers, now: i64) -> Option<i64> {
    let raw = header_text(headers, "retry-after")?;
    let seconds = num::number(raw);
    if seconds.is_finite() {
        return Some((seconds * 1000.0).max(0.0).ceil() as i64);
    }
    date::parse_ms(raw).map(|at| (at - now).max(0))
}

/// When an exhausted limit resets, in unix ms: the body's `resets_at` (seconds) or `resets_in_seconds`, else the latest
/// `x-codex-{primary,secondary}-reset-at` among the windows at 100% (`codex-rs/codex-api/src/api_bridge.rs`, `ext/image-generation/src/tool.rs`).
fn quota_resets_at(error: Option<&Map<String, Value>>, headers: &Headers, now: i64) -> Option<i64> {
    let number = |key: &str| error.and_then(|error| error.get(key)).and_then(Value::as_f64);
    if let Some(at) = number("resets_at") {
        return Some((at * 1000.0) as i64);
    }
    if let Some(seconds) = number("resets_in_seconds") {
        return Some((now as f64 + seconds * 1000.0) as i64);
    }
    let mut latest: Option<f64> = None;
    for window in ["primary", "secondary"] {
        let used = header_number(headers, &format!("x-codex-{window}-used-percent"));
        let at = header_number(headers, &format!("x-codex-{window}-reset-at"));
        if let (Some(used), Some(at)) = (used, at)
            && used >= 100.0
            && at > 0.0
        {
            latest = Some(latest.unwrap_or(0.0).max(at * 1000.0));
        }
    }
    latest.map(|at| at as i64)
}

/// What a non-2xx answer means.
pub fn classify_failure(status: i64, headers: &Headers, body_text: &str, now: i64) -> UpstreamFailure {
    let json = json::parse(body_text).unwrap_or_default();
    let error = json::record(json.as_object().and_then(|body| body.get("error")));
    let text = |key: &str| error.and_then(|error| error.get(key)).and_then(Value::as_str);
    let (kind, code, message) = (text("type").unwrap_or(""), text("code").unwrap_or(""), text("message").unwrap_or(""));
    if status == 401 {
        return UpstreamFailure::Auth;
    }
    if kind == "usage_not_included" || code == "usage_not_included" {
        return UpstreamFailure::FreePlan;
    }
    if kind == "usage_limit_reached" {
        if text("plan_type").is_some_and(|plan| plan.to_lowercase() == "free") {
            return UpstreamFailure::FreePlan;
        }
        return UpstreamFailure::Quota { resets_at: quota_resets_at(error, headers, now) };
    }
    let exhausted = re!(r"^(insufficient_quota|credit_balance_exhausted|.*_usage_limit_exceeded|.*_spend_limit_exceeded)$");
    if status == 429 && (kind == "insufficient_quota" || exhausted.test(code)) {
        return UpstreamFailure::Quota { resets_at: quota_resets_at(error, headers, now) };
    }
    if status == 400 || status == 403 {
        // Codes and types the image endpoint and the Responses API use for a policy refusal.
        let safety = re!(r"moderation|safety|content_policy|policy_violation|invalid_prompt|cyber_policy|bio_policy", "i");
        if safety.test(code) || safety.test(kind) || re!(r"safety system", "i").test(message) {
            let message = clip(message).unwrap_or_else(|| "The request was refused by the safety system.".to_owned());
            return UpstreamFailure::Safety { message };
        }
        if status == 400 {
            return UpstreamFailure::Invalid { message: clip(message).unwrap_or_else(|| "ChatGPT refused the request as invalid.".to_owned()) };
        }
    }
    if status == 429 || status >= 500 {
        return UpstreamFailure::Transient { status: Some(status), retry_after_ms: retry_after_ms(headers, now) };
    }
    UpstreamFailure::Unexpected { status }
}

/// `(ms, signal)`: waits `ms`; fails with the signal's reason when it aborts.
pub type AbortableSleep = Rc<dyn Fn(i64, AbortSignal) -> LocalBoxFuture<'static, Result<()>>>;

/// What [`post_image_request`] runs on.
#[derive(Clone)]
pub struct UpstreamDeps {
    pub fetch: FetchFn,
    pub sleep: AbortableSleep,
    /// Unix ms.
    pub now: Rc<dyn Fn() -> i64>,
    /// Only `warn` is used; nothing is logged without it.
    pub logger: Option<Rc<dyn Logger>>,
}

fn abort_reason(signal: &AbortSignal) -> Error {
    signal.reason().unwrap_or_else(|| Error::named("AbortError", "The operation was aborted."))
}

/// An answer's body, or its first bytes when it was `over` the limit.
#[derive(Default)]
struct Body {
    bytes: Vec<u8>,
    over: bool,
}

/// An answer's body, read while it streams and never past `max` bytes: `over` when it had more (the rest is not read). Fails when the body breaks off.
async fn read_body(res: &Response, max: usize) -> Result<Body> {
    let Some(stream) = res.body() else { return Ok(Body::default()) };
    let reader = stream.get_reader()?;
    let mut bytes = Vec::new();
    while let Some(chunk) = reader.read().await? {
        if bytes.len() + chunk.len() > max {
            _ = reader.cancel(None).await;
            bytes.extend_from_slice(&chunk[..max - bytes.len()]);
            return Ok(Body { bytes, over: true });
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(Body { bytes, over: false })
}

/// One attempt: the image, or a failure that may be retried. An [`UpstreamError`] is final.
async fn attempt(deps: &UpstreamDeps, url: &str, init: RequestInit, signal: &AbortSignal) -> Result<std::result::Result<UpstreamImage, UpstreamFailure>> {
    let warn = |line: &str| {
        if let Some(logger) = &deps.logger {
            logger.warn(line);
        }
    };
    let res = (deps.fetch)(url.to_owned(), init).await?;
    let status = i64::from(res.status());
    if !res.ok() {
        // A refusal's body is only classified: what of it arrives, at most its head.
        let head = read_body(&res, MAX_ERROR_BODY_BYTES).await.unwrap_or_default();
        return Ok(Err(classify_failure(status, res.headers(), &String::from_utf8_lossy(&head.bytes), (deps.now)())));
    }
    let Ok(body) = read_body(&res, MAX_RESPONSE_BYTES).await else {
        if signal.aborted() {
            return Err(abort_reason(signal));
        }
        // The image was made (and counted against the plan) but did not arrive whole: never asked for again here.
        warn(&format!("gpt-image: the image endpoint's answer broke off (HTTP {status}); not retried"));
        return Err(UpstreamError::new(UpstreamFailure::Transient { status: None, retry_after_ms: None }).into());
    };
    let json = if body.over { Value::Null } else { json::parse(&String::from_utf8_lossy(&body.bytes)).unwrap_or_default() };
    if let Some(image) = parse_image_response(&json) {
        return Ok(Ok(image));
    }
    let keys = json.as_object().map(|record| json::keys(record).into_iter().take(12).collect::<Vec<_>>().join(",")).filter(|keys| !keys.is_empty());
    let size = if body.over { format!("over {MAX_RESPONSE_BYTES}") } else { body.bytes.len().to_string() };
    let keys = keys.as_deref().unwrap_or("none");
    warn(&format!("gpt-image: unexpected answer from the image endpoint (HTTP {status}, {size} bytes, keys: {keys})"));
    Err(UpstreamError::new(UpstreamFailure::Unexpected { status }).into())
}

/// One image request, retried per the module rules. Answers the image or fails with an [`UpstreamError`]; with the signal's reason once `signal`
/// aborts.
pub async fn post_image_request(deps: &UpstreamDeps, credentials: &UpstreamCredentials, input: &ImageRequestInput, signal: &AbortSignal) -> Result<UpstreamImage> {
    let ImageRequest { url, body } = build_image_request(input);
    let payload: Bytes = json::stringify(&body).into();
    let mut last = UpstreamFailure::Transient { status: None, retry_after_ms: None };
    for number in 1..=MAX_ATTEMPTS {
        if signal.aborted() {
            return Err(abort_reason(signal));
        }
        let init = RequestInit {
            method: Some("POST".to_owned()),
            headers: request_headers(credentials).into_iter().collect::<HttpHeaders>().into(),
            body: payload.clone().into(),
            signal: Some(signal.clone()),
            ..Default::default()
        };
        last = match attempt(deps, &url, init, signal).await {
            Ok(Ok(image)) => return Ok(image),
            Ok(Err(failure)) => failure,
            Err(error) if error.is::<UpstreamError>() => return Err(error),
            Err(_) if signal.aborted() => return Err(abort_reason(signal)),
            // A network failure (DNS, reset, TLS): retried like a 5xx.
            Err(_) => UpstreamFailure::Transient { status: None, retry_after_ms: None },
        };
        let UpstreamFailure::Transient { status, retry_after_ms } = last else { break };
        if number == MAX_ATTEMPTS {
            break;
        }
        let wait = retry_after_ms.unwrap_or(BASE_BACKOFF_MS << (number - 1));
        if wait > MAX_RETRY_AFTER_MS {
            break;
        }
        if let Some(logger) = &deps.logger {
            let status = status.map_or_else(|| "a network error".to_owned(), |status| status.to_string());
            let seconds = num::to_string(num::round(wait as f64 / 100.0) / 10.0);
            logger.warn(&format!("gpt-image: the image endpoint answered {status}; retrying in {seconds} s"));
        }
        (deps.sleep)(wait, signal.clone()).await?;
    }
    Err(UpstreamError::new(last).into())
}
