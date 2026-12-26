//! Port of apps/daemon/src/codex-device-auth.ts
//!
//! The device-code login the codex CLI's own `codex login --device-auth` performs (codex-rs `login/src/device_code_auth.rs`;
//! endpoints read from the 0.159 binary and the user-code response shape verified live, 2026-10-18). Not RFC 8628:
//! auth.openai.com issues a `device_auth_id` + user code, the poll answers 403/404 until the user approves on `/codex/device`,
//! then hands back an authorization code with its PKCE verifier, which is exchanged at the ordinary token endpoint against the
//! `/deviceauth/callback` redirect.
use crate::device_link::{DeviceAuth, DeviceAuthPoll, DeviceAuthStart};
use async_trait::async_trait;
use rt::Result;
use serde_json::Value;

const USER_CODE_URL: &str = "https://auth.openai.com/api/accounts/deviceauth/usercode";
const POLL_URL: &str = "https://auth.openai.com/api/accounts/deviceauth/token";
const VERIFICATION_URL: &str = "https://auth.openai.com/codex/device";
const REDIRECT_URI: &str = "https://auth.openai.com/deviceauth/callback";
/// The CLI gives up after 15 minutes when the server names no expiry.
const DEFAULT_EXPIRES_IN_SEC: f64 = 15.0 * 60.0;
const REQUEST_TIMEOUT_MS: i64 = 10_000;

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
        todo!()
    }
    async fn poll(&self, handle: &CodexDeviceHandle) -> Result<DeviceAuthPoll<CodexDeviceTokens>> {
        todo!()
    }
}

/// Build the codex CLI's native `auth.json` from a completed device login, ready for `AgentAccountsService::import_account`: the
/// shape `codex login` writes. The ChatGPT account id comes from the id_token's OpenAI auth claim. TS's default `now` is the clock.
pub fn codex_auth_json_from_device_tokens(tokens: &CodexDeviceTokens, now: i64) -> Value {
    todo!()
}
