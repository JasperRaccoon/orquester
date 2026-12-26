//! Port of apps/daemon/src/grok-device-auth.ts
//!
//! Direct RFC 8628 device-code login against xAI's OIDC issuer: the same standard flow (endpoints, client id, grant) the grok
//! CLI's own `grok login --device-auth` performs. Verified live against `auth.x.ai/.well-known/openid-configuration`
//! (2026-08-06): device endpoint `/oauth2/device/code`, token endpoint `/oauth2/token`, standard
//! `authorization_pending`/`slow_down` polling semantics.
use crate::device_link::{DeviceAuth, DeviceAuthPoll, DeviceAuthStart};
use async_trait::async_trait;
use rt::Result;
use serde_json::Value;

const DEVICE_CODE_URL: &str = "https://auth.x.ai/oauth2/device/code";
const TOKEN_URL: &str = "https://auth.x.ai/oauth2/token";
/// offline_access → refresh token; openid/profile/email → id_token identity; api:access → the scope grok CLI ≥ 1.0 API calls ride
/// on (0.x used grok-cli:access, kept for old binaries; a token without api:access gets "403 permission-denied: OAuth2 token
/// missing required scope: api:access"); conversations/workspaces read+write → CLI feature gates ("no OAuth credentials for
/// conversations:read"). Mirrors what the CLI's own browser login is granted. Refresh grants can never WIDEN scope, so an account
/// linked with a narrower list stays narrow until re-linked.
const DEVICE_SCOPE: &str = "openid profile email offline_access grok-cli:access api:access \
     conversations:read conversations:write workspaces:read workspaces:write";
const REQUEST_TIMEOUT_MS: i64 = 10_000;

/// The tokens of a granted Grok link.
#[derive(Clone, PartialEq)]
pub struct GrokDeviceTokens {
    pub access_token: String,
    pub refresh_token: String,
    /// Seconds from now.
    pub expires_in: Option<f64>,
    pub id_token: Option<String>,
}

/// TS `httpGrokDeviceAuth`: the RFC 8628 authorization and token-polling protocol; the polling handle is the device code.
#[derive(Clone, Copy, Debug, Default)]
pub struct HttpGrokDeviceAuth;

#[async_trait(?Send)]
impl DeviceAuth<String, GrokDeviceTokens> for HttpGrokDeviceAuth {
    async fn start(&self) -> Result<DeviceAuthStart<String>> {
        todo!()
    }
    async fn poll(&self, device_code: &String) -> Result<DeviceAuthPoll<GrokDeviceTokens>> {
        todo!()
    }
}

/// Build the grok CLI's native `auth.json` from a completed device grant, ready for `AgentAccountsService::import_account`.
/// Identity (email/user_id) comes from the id_token claims when present. It is cosmetic only (it feeds the account label); the CLI
/// treats profile fields as optional (verified against the real binary). TS's default `now` is the clock. Fails when the expiry is
/// no valid date.
pub fn grok_auth_json_from_device_tokens(tokens: &GrokDeviceTokens, now: i64) -> Result<Value> {
    todo!()
}
