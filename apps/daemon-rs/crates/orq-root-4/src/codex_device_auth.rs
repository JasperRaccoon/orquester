//! Port of apps/daemon/src/codex-device-auth.ts
//!
//! The device-code login the codex CLI's own `codex login --device-auth` performs (codex-rs `login/src/device_code_auth.rs`;
//! endpoints read from the 0.159 binary and the user-code response shape verified live, 2026-10-18). Not RFC 8628:
//! auth.openai.com issues a `device_auth_id` + user code, the poll answers 403/404 until the user approves on `/codex/device`,
//! then hands back an authorization code with its PKCE verifier, which is exchanged at the ordinary token endpoint against the
//! `/deviceauth/callback` redirect.
use crate::agent_account_identity::decode_jwt_payload;
use crate::agent_account_refresh::{CODEX_CLIENT_ID, CODEX_TOKEN_URL};
use crate::device_link::{DeviceAuth, DeviceAuthPoll, DeviceAuthPrompt, DeviceAuthStart, DeviceAuthStartError};
use async_trait::async_trait;
use rt::abort::AbortSignal;
use rt::fetch::RequestInit;
use rt::url::UrlSearchParams;
use rt::{Error, Result, date, json, num};
use serde_json::{Map, Value, json};

const USER_CODE_URL: &str = "https://auth.openai.com/api/accounts/deviceauth/usercode";
const POLL_URL: &str = "https://auth.openai.com/api/accounts/deviceauth/token";
const VERIFICATION_URL: &str = "https://auth.openai.com/codex/device";
const REDIRECT_URI: &str = "https://auth.openai.com/deviceauth/callback";
/// The CLI gives up after 15 minutes when the server names no expiry.
const DEFAULT_EXPIRES_IN_SEC: f64 = 15.0 * 60.0;
const REQUEST_TIMEOUT_MS: i64 = 10_000;

/// An answer and its status; `Err` is the message of a request that got none.
pub(crate) async fn post(url: &str, body: String, content_type: &str) -> std::result::Result<(u16, Value), String> {
    let init = RequestInit {
        method: Some("POST".into()),
        headers: [("Content-Type", content_type)].into(),
        body: body.into(),
        signal: Some(AbortSignal::timeout(REQUEST_TIMEOUT_MS)),
        ..Default::default()
    };
    let res = rt::fetch(url, init).await.map_err(|error| error.message().to_owned())?;
    let body = res.json().await.unwrap_or_else(|_| json!({}));
    Ok((res.status(), body))
}

/// `body[key]` of a body that may be `null`, which TS trips over.
pub(crate) fn readable(body: &Value, key: &str) -> Result<()> {
    if body.is_null() { Err(Error::type_error(format!("Cannot read properties of null (reading '{key}')"))) } else { Ok(()) }
}

fn str<'v>(body: &'v Value, key: &str) -> &'v str {
    json::get_str(body, &[key]).unwrap_or("")
}

fn is_ok(status: u16) -> bool {
    (200..300).contains(&status)
}

/// A provider error body's most readable reason.
fn reason(body: &Value, status: u16) -> String {
    let error = str(body, "error");
    if !error.is_empty() {
        let description = str(body, "error_description");
        return if description.is_empty() { error } else { description }.to_owned();
    }
    match json::get_str(body, &["error", "message"]) {
        Some(message) if !message.is_empty() => message.to_owned(),
        _ => format!("HTTP {status}"),
    }
}
/// What a Codex poll needs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CodexDeviceHandle {
    pub device_auth_id: String,
    pub user_code: String,
}

/// The tokens of a granted Codex link.
#[derive(Clone, PartialEq, Eq)]
pub struct CodexDeviceTokens {
    pub id_token: String,
    pub access_token: String,
    pub refresh_token: String,
}

/// TS `httpCodexDeviceAuth`: the protocol over `fetch`.
#[derive(Clone, Copy, Debug, Default)]
pub struct HttpCodexDeviceAuth;

#[async_trait(?Send)]
impl DeviceAuth<CodexDeviceHandle, CodexDeviceTokens> for HttpCodexDeviceAuth {
    async fn start(&self) -> Result<DeviceAuthStart<CodexDeviceHandle>> {
        let refused = |error: String, status: Option<u16>| Ok(Err(DeviceAuthStartError { error, status }));
        let (status, b) = match post(USER_CODE_URL, json::stringify(&json!({ "client_id": CODEX_CLIENT_ID })), "application/json").await {
            Ok(res) => res,
            Err(error) => return refused(error, None),
        };
        readable(&b, "device_auth_id")?;
        let device_auth_id = str(&b, "device_auth_id");
        let user_code = if str(&b, "user_code").is_empty() { str(&b, "usercode") } else { str(&b, "user_code") };
        // The CLI reads a 404 here as the server not offering device login.
        if status == 404 {
            return refused("OpenAI device code login is not enabled; import a Codex auth.json instead.".into(), Some(404));
        }
        if !is_ok(status) || device_auth_id.is_empty() || user_code.is_empty() {
            return refused(format!("OpenAI device authorization failed: {}", reason(&b, status)), Some(status));
        }
        // The server sends `interval` as a numeric string.
        let interval = b.get("interval").map_or(f64::NAN, num::number_value);
        let expires_at_ms = date::parse(str(&b, "expires_at"));
        let expires_in = if expires_at_ms.is_finite() {
            num::round((expires_at_ms - date::now() as f64) / 1000.0).max(1.0)
        } else {
            DEFAULT_EXPIRES_IN_SEC
        };
        Ok(Ok(DeviceAuthPrompt {
            url: VERIFICATION_URL.into(),
            user_code: user_code.to_owned(),
            handle: CodexDeviceHandle { device_auth_id: device_auth_id.to_owned(), user_code: user_code.to_owned() },
            interval_sec: if interval.is_finite() && interval > 0.0 { interval } else { 5.0 },
            expires_in,
        }))
    }
    async fn poll(&self, handle: &CodexDeviceHandle) -> Result<DeviceAuthPoll<CodexDeviceTokens>> {
        let failed = |error: String| Ok(DeviceAuthPoll::Error { error });
        let asked = json!({ "device_auth_id": handle.device_auth_id, "user_code": handle.user_code });
        // A transient network failure is not a verdict: keep waiting.
        let Ok((status, body)) = post(POLL_URL, json::stringify(&asked), "application/json").await else {
            return Ok(DeviceAuthPoll::Wait { slow_down: false });
        };
        // Nor is a server that is overloaded or down.
        if status == 429 || status >= 500 {
            return Ok(DeviceAuthPoll::Wait { slow_down: status == 429 });
        }
        // Not approved yet.
        if status == 403 || status == 404 {
            return Ok(DeviceAuthPoll::Wait { slow_down: false });
        }
        if !is_ok(status) {
            readable(&body, "error")?;
            return failed(format!("OpenAI device authorization failed: {}", reason(&body, status)));
        }
        readable(&body, "authorization_code")?;
        let code = str(&body, "authorization_code");
        let verifier = str(&body, "code_verifier");
        if code.is_empty() || verifier.is_empty() {
            return failed("OpenAI returned no authorization code".into());
        }

        let form = UrlSearchParams::from_pairs([
            ("grant_type", "authorization_code"),
            ("code", code),
            ("redirect_uri", REDIRECT_URI),
            ("client_id", CODEX_CLIENT_ID),
            ("code_verifier", verifier),
        ]);
        // The authorization code is single-use: a failed exchange is final.
        let (status, b) = match post(CODEX_TOKEN_URL, form.to_string(), "application/x-www-form-urlencoded").await {
            Ok(exchange) => exchange,
            Err(error) => return failed(format!("OpenAI token exchange failed: {error}")),
        };
        if !is_ok(status) {
            readable(&b, "error")?;
            return failed(format!("OpenAI token exchange failed: {}", reason(&b, status)));
        }
        readable(&b, "id_token")?;
        let token = |key: &str| str(&b, key).to_owned();
        let tokens = CodexDeviceTokens { id_token: token("id_token"), access_token: token("access_token"), refresh_token: token("refresh_token") };
        if tokens.id_token.is_empty() || tokens.access_token.is_empty() || tokens.refresh_token.is_empty() {
            return failed("OpenAI returned no usable token set".into());
        }
        Ok(DeviceAuthPoll::Ok { tokens })
    }
}

/// Build the codex CLI's native `auth.json` from a completed device login, ready for `AgentAccountsService::import_account`: the
/// shape `codex login` writes. The ChatGPT account id comes from the id_token's OpenAI auth claim. TS's default `now` is the clock.
pub fn codex_auth_json_from_device_tokens(tokens: &CodexDeviceTokens, now: i64) -> Value {
    let claims = decode_jwt_payload(&tokens.id_token);
    let auth = claims.as_ref().and_then(|c| c.get("https://api.openai.com/auth"));
    let account_id = auth.and_then(|a| json::get_str(a, &["chatgpt_account_id"])).filter(|id| !id.is_empty());
    let mut stored = Map::new();
    stored.insert("id_token".into(), json!(tokens.id_token));
    stored.insert("access_token".into(), json!(tokens.access_token));
    stored.insert("refresh_token".into(), json!(tokens.refresh_token));
    if let Some(account_id) = account_id {
        stored.insert("account_id".into(), json!(account_id));
    }
    json!({ "auth_mode": "chatgpt", "OPENAI_API_KEY": null, "tokens": stored, "last_refresh": date::iso(now) })
}
