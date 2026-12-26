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
use rt::fetch::{FetchFn, Headers};
use rt::stream::Bytes;
use rt::{ErrorClass, LocalBoxFuture, Result};
use serde_json::{Map, Value};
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
}

/// [`build_image_request`]'s answer.
#[derive(Clone, Debug, PartialEq)]
pub struct ImageRequest {
    pub url: String,
    pub body: Map<String, Value>,
}

/// The endpoint and JSON body for one request.
pub fn build_image_request(input: &ImageRequestInput) -> ImageRequest {
    todo!()
}

/// The request headers: the bearer, the workspace, Codex's originator.
pub fn request_headers(credentials: &UpstreamCredentials) -> IndexMap<String, String> {
    todo!()
}

/// The image an answer holds, or `None` when it is not the documented shape. `Value::Null` for a body that is not JSON.
pub fn parse_image_response(json: &Value) -> Option<UpstreamImage> {
    todo!()
}

/// `Retry-After` in ms (seconds or an HTTP date), or `None`. `now` is unix ms.
pub fn retry_after_ms(headers: &Headers, now: i64) -> Option<i64> {
    todo!()
}

/// What a non-2xx answer means.
pub fn classify_failure(status: i64, headers: &Headers, body_text: &str, now: i64) -> UpstreamFailure {
    todo!()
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

/// One image request, retried per the module rules. Answers the image or fails with an [`UpstreamError`]; with the signal's reason once `signal`
/// aborts.
pub async fn post_image_request(deps: &UpstreamDeps, credentials: &UpstreamCredentials, input: &ImageRequestInput, signal: &AbortSignal) -> Result<UpstreamImage> {
    todo!()
}
