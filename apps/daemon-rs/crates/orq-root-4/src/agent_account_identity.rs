//! Port of apps/daemon/src/agent-account-identity.ts
//!
//! What a CLI's credential file says about its login. Every `parsed` is the file as read; `Value::Null` stands for TS's
//! `undefined` (an unreadable file).
use orq_config_3::config_pkg::AgentAccountAgent;
use rt::{date::Date, json, str16};
use serde_json::{Map, Value};

/// The agent a credential file belongs to.
pub type DetectedAgent = AgentAccountAgent;

/// Which CLI wrote this credential file.
pub fn detect_agent_from_blob(parsed: &Value) -> Option<DetectedAgent> {
    if parsed.get("claudeAiOauth").is_some_and(|v| v.is_object() || v.is_array()) {
        return Some(DetectedAgent::Claude);
    }
    if json::get_str(parsed, &["tokens", "access_token"]).is_some() {
        return Some(DetectedAgent::Codex);
    }
    grok_auth_entry(parsed).map(|_| DetectedAgent::Grok)
}

/// The grok CLI's `auth.json` is keyed by `"<oidc issuer>::<client id>"` with the token record as the value (`key` = access
/// token). Prefers the auth.x.ai (SuperGrok) entry when several accumulate: same rule as the usage source.
pub fn grok_auth_entry(parsed: &Value) -> Option<&Map<String, Value>> {
    let mut entries = parsed.as_object()?.iter().filter(|(k, v)| k.contains("::") && filled(v.get("key")).is_some()).peekable();
    let first = entries.peek().map(|(_, v)| *v);
    entries.find(|(k, _)| k.contains("auth.x.ai")).map(|(_, v)| v).or(first)?.as_object()
}

/// `typeof v === "string" && v ? v : null`.
fn filled(v: Option<&Value>) -> Option<&str> {
    v.and_then(Value::as_str).filter(|s| !s.is_empty())
}
/// What [`parse_grok_identity`] answers.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GrokIdentity {
    pub email: Option<String>,
    pub user_id: Option<String>,
}

/// The identity fields of the preferred `auth.json` entry.
pub fn parse_grok_identity(parsed: &Value) -> GrokIdentity {
    let Some(entry) = grok_auth_entry(parsed) else { return GrokIdentity::default() };
    GrokIdentity { email: filled(entry.get("email")).map(str::to_owned), user_id: filled(entry.get("user_id")).map(str::to_owned) }
}

/// Whether a Claude credential blob carries a usable OAuth token: a refresh token alone can recover, an access token alone
/// works until it expires. A stale or logged-out keychain entry keeps the record but with both tokens empty.
pub fn claude_blob_has_tokens(parsed: &Value) -> bool {
    ["accessToken", "refreshToken"].iter().any(|key| json::get_str(parsed, &["claudeAiOauth", key]).is_some_and(|t| !t.is_empty()))
}

/// What [`claude_login_status`] answers.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ClaudeLoginStatus {
    /// ISO.
    pub login_expires_at: Option<String>,
    pub needs_reauth: bool,
}

/// Only safe login metadata leaves the daemon. Access-token expiry is a login deadline only when there is no refresh token
/// to renew it.
pub fn claude_login_status(parsed: &Value) -> ClaudeLoginStatus {
    let has_refresh = json::get_str(parsed, &["claudeAiOauth", "refreshToken"]).is_some_and(|t| !t.is_empty());
    let expiry = json::get(parsed, &["claudeAiOauth", "refreshTokenExpiresAt"])
        .filter(|v| !v.is_null())
        .or_else(|| if has_refresh { None } else { json::get(parsed, &["claudeAiOauth", "expiresAt"]) });
    ClaudeLoginStatus {
        login_expires_at: expiry.and_then(Value::as_f64).and_then(|ms| Date::new(ms).to_iso_string().ok()),
        needs_reauth: !claude_blob_has_tokens(parsed),
    }
}

/// `claudeAiOauth.subscriptionType`.
pub fn claude_plan_from_blob(parsed: &Value) -> Option<String> {
    json::get_str(parsed, &["claudeAiOauth", "subscriptionType"]).filter(|t| !t.is_empty()).map(str::to_owned)
}

/// The claims of a JWT, unverified; `None` when it does not decode to an object.
pub fn decode_jwt_payload(jwt: &str) -> Option<Map<String, Value>> {
    let payload = jwt.split('.').nth(1)?;
    match json::parse(&rt::buffer::to_utf8(&rt::base64::decode(payload))) {
        Ok(Value::Object(claims)) => Some(claims),
        _ => None,
    }
}

/// What [`parse_codex_identity`] answers.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CodexIdentity {
    pub email: Option<String>,
    pub account_id: Option<String>,
}

/// The email of the id token and the ChatGPT account id (the file's own, else the id token's claim).
pub fn parse_codex_identity(parsed: &Value) -> CodexIdentity {
    let Some(tokens) = json::get_object(parsed, &["tokens"]) else { return CodexIdentity::default() };
    let claims = tokens.get("id_token").and_then(Value::as_str).and_then(decode_jwt_payload);
    let claim = |name: &str| claims.as_ref().and_then(|c| c.get(name)).and_then(Value::as_str).map(str::to_owned);
    CodexIdentity {
        email: claim("email"),
        account_id: tokens.get("account_id").and_then(Value::as_str).map(str::to_owned).or_else(|| claim("chatgpt_account_id")),
    }
}

/// The ChatGPT plan a Codex `auth.json` names (`plus`, `pro`, `team`, `free`, …): the access token's
/// `https://api.openai.com/auth` → `chatgpt_plan_type` claim, else the id token's. `None` when neither says. A display and
/// eligibility hint only: the token can predate a plan change.
pub fn parse_codex_plan(parsed: &Value) -> Option<String> {
    for key in ["access_token", "id_token"] {
        let claims = json::get_str(parsed, &["tokens", key]).and_then(decode_jwt_payload);
        let auth = claims.as_ref().and_then(|c| c.get("https://api.openai.com/auth"));
        let plan = auth.and_then(|a| a.get("chatgpt_plan_type")).and_then(Value::as_str).map(str16::trim);
        if let Some(plan) = plan.filter(|p| !p.is_empty()) {
            return Some(plan.to_lowercase());
        }
    }
    None
}

#[cfg(test)]
#[path = "agent_account_identity_test.rs"]
pub(crate) mod agent_account_identity_test;
