//! Port of apps/daemon/src/grok-device-auth.ts
//!
//! Direct RFC 8628 device-code login against xAI's OIDC issuer: the same standard flow (endpoints, client id, grant) the grok
//! CLI's own `grok login --device-auth` performs. Verified live against `auth.x.ai/.well-known/openid-configuration`
//! (2026-08-06): device endpoint `/oauth2/device/code`, token endpoint `/oauth2/token`, standard
//! `authorization_pending`/`slow_down` polling semantics.
use crate::agent_account_identity::decode_jwt_payload;
use crate::agent_account_refresh::{GROK_OIDC_CLIENT_ID, GROK_OIDC_ISSUER};
use crate::codex_device_auth::{post, readable};
use crate::device_link::{DeviceAuth, DeviceAuthPoll, DeviceAuthPrompt, DeviceAuthStart, DeviceAuthStartError};
use async_trait::async_trait;
use rt::date::{self, Date};
use rt::url::UrlSearchParams;
use rt::{Result, json};
use serde_json::{Map, Value, json};

const DEVICE_CODE_URL: &str = "https://auth.x.ai/oauth2/device/code";
const TOKEN_URL: &str = "https://auth.x.ai/oauth2/token";
/// offline_access → refresh token; openid/profile/email → id_token identity; api:access → the scope grok CLI ≥ 1.0 API calls ride
/// on (0.x used grok-cli:access, kept for old binaries; a token without api:access gets "403 permission-denied: OAuth2 token
/// missing required scope: api:access"); conversations/workspaces read+write → CLI feature gates ("no OAuth credentials for
/// conversations:read"). Mirrors what the CLI's own browser login is granted. Refresh grants can never WIDEN scope, so an account
/// linked with a narrower list stays narrow until re-linked.
const DEVICE_SCOPE: &str = "openid profile email offline_access grok-cli:access api:access \
     conversations:read conversations:write workspaces:read workspaces:write";


/// [`post`]'s request (10 s at most) with a form body.
async fn form<const N: usize>(url: &str, fields: [(&str, &str); N]) -> std::result::Result<(u16, Value), String> {
    post(url, UrlSearchParams::from_pairs(fields).to_string(), "application/x-www-form-urlencoded").await
}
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
        let (status, b) = match form(DEVICE_CODE_URL, [("client_id", GROK_OIDC_CLIENT_ID), ("scope", DEVICE_SCOPE)]).await {
            Ok(res) => res,
            Err(error) => return Ok(Err(DeviceAuthStartError { error, status: None })),
        };
        readable(&b, "device_code")?;
        let string = |key: &str| json::get_str(&b, &[key]).unwrap_or("");
        let device_code = string("device_code");
        let complete = string("verification_uri_complete");
        let url = if complete.is_empty() { string("verification_uri") } else { complete };
        if !(200..300).contains(&status) || device_code.is_empty() || url.is_empty() {
            let detail = json::get_str(&b, &["error"]).map_or_else(|| format!("HTTP {status}"), str::to_owned);
            return Ok(Err(DeviceAuthStartError { error: format!("xAI device authorization failed: {detail}"), status: Some(status) }));
        }
        let seconds = |key: &str, default: f64| json::get_num(&b, &[key]).filter(|n| *n > 0.0).unwrap_or(default);
        Ok(Ok(DeviceAuthPrompt {
            url: url.to_owned(),
            user_code: string("user_code").to_owned(),
            handle: device_code.to_owned(),
            interval_sec: seconds("interval", 5.0),
            expires_in: seconds("expires_in", 1800.0),
        }))
    }
    async fn poll(&self, device_code: &String) -> Result<DeviceAuthPoll<GrokDeviceTokens>> {
        let fields = [("grant_type", "urn:ietf:params:oauth:grant-type:device_code"), ("device_code", device_code), ("client_id", GROK_OIDC_CLIENT_ID)];
        // A transient network failure is not a verdict: keep waiting.
        let Ok((status, b)) = form(TOKEN_URL, fields).await else { return Ok(DeviceAuthPoll::Wait { slow_down: false }) };
        // Nor is a server that is overloaded or down.
        if status == 429 || status >= 500 {
            return Ok(DeviceAuthPoll::Wait { slow_down: status == 429 });
        }
        let string = |key: &str| json::get_str(&b, &[key]).unwrap_or("").to_owned();
        if (200..300).contains(&status) {
            readable(&b, "access_token")?;
            let (access_token, refresh_token) = (string("access_token"), string("refresh_token"));
            if access_token.is_empty() || refresh_token.is_empty() {
                return Ok(DeviceAuthPoll::Error { error: "xAI returned no usable token pair".into() });
            }
            let id_token = Some(string("id_token")).filter(|t| !t.is_empty());
            return Ok(DeviceAuthPoll::Ok {
                tokens: GrokDeviceTokens { access_token, refresh_token, expires_in: json::get_num(&b, &["expires_in"]), id_token },
            });
        }
        readable(&b, "error")?;
        let code = string("error");
        if code == "authorization_pending" {
            return Ok(DeviceAuthPoll::Wait { slow_down: false });
        }
        if code == "slow_down" {
            return Ok(DeviceAuthPoll::Wait { slow_down: true });
        }
        let description = Some(string("error_description")).filter(|d| !d.is_empty()).unwrap_or(code);
        Ok(DeviceAuthPoll::Error { error: if description.is_empty() { format!("HTTP {status}") } else { description } })
    }
}

/// Build the grok CLI's native `auth.json` from a completed device grant, ready for `AgentAccountsService::import_account`.
/// Identity (email/user_id) comes from the id_token claims when present. It is cosmetic only (it feeds the account label); the CLI
/// treats profile fields as optional (verified against the real binary). TS's default `now` is the clock. Fails when the expiry is
/// no valid date.
pub fn grok_auth_json_from_device_tokens(tokens: &GrokDeviceTokens, now: i64) -> Result<Value> {
    let claims = tokens.id_token.as_deref().filter(|t| !t.is_empty()).and_then(decode_jwt_payload);
    let access_claims = decode_jwt_payload(&tokens.access_token);
    let claim = |name: &str| {
        let of = |claims: &Option<Map<String, Value>>| {
            claims.as_ref().and_then(|c| c.get(name)).and_then(Value::as_str).filter(|v| !v.is_empty()).map(str::to_owned)
        };
        of(&claims).or_else(|| of(&access_claims))
    };
    let mut entry = Map::new();
    entry.insert("key".into(), json!(tokens.access_token));
    entry.insert("auth_mode".into(), json!("oidc"));
    entry.insert("refresh_token".into(), json!(tokens.refresh_token));
    entry.insert("create_time".into(), json!(date::iso(now)));
    entry.insert("oidc_issuer".into(), json!(GROK_OIDC_ISSUER));
    entry.insert("oidc_client_id".into(), json!(GROK_OIDC_CLIENT_ID));
    if let Some(expires_in) = tokens.expires_in.filter(|s| *s > 0.0) {
        entry.insert("expires_at".into(), json!(Date::new(now as f64 + expires_in * 1000.0).to_iso_string()?));
    }
    if let Some(email) = claim("email") {
        entry.insert("email".into(), json!(email));
    }
    if let Some(sub) = claim("sub") {
        entry.insert("user_id".into(), json!(sub));
    }
    Ok(json!({ format!("{GROK_OIDC_ISSUER}::{GROK_OIDC_CLIENT_ID}"): entry }))
}

#[cfg(test)]
#[path = "grok_device_auth_test.rs"]
mod grok_device_auth_test;
