//! Port of apps/daemon/src/agent-account-identity.test.ts
use crate::agent_account_identity::{ClaudeLoginStatus, claude_login_status, detect_agent_from_blob, parse_codex_identity, parse_codex_plan, parse_grok_identity};
use orq_config_3::config_pkg::AgentAccountAgent;
use rt::json::Value;
use rt::{base64, date};
use serde_json::json;

/// An unsigned token with these claims.
pub(crate) fn jwt(payload: Value) -> String {
    let b64 = |value: &Value| base64::encode_url(rt::json::stringify(value));
    format!("{}.{}.", b64(&json!({ "alg": "none" })), b64(&payload))
}

/// returns null for unknown shapes
#[test]
fn unknown_shapes_are_no_agent() {
    assert_eq!(detect_agent_from_blob(&json!({ "foo": 1 })), None);
    assert_eq!(detect_agent_from_blob(&json!("nope")), None);
}

/// Claude login expiry uses the refresh lifetime, not routine access-token rotation
#[test]
fn claude_login_expiry_uses_the_refresh_lifetime() {
    let expires_at = date::parse("2026-10-12T12:00:00Z");
    let oauth = json!({
        "accessToken": "secret", "refreshToken": "refresh-secret", "expiresAt": expires_at, "refreshTokenExpiresAt": date::parse("2026-10-19T12:00:00Z")
    });
    let status = |oauth: Value| claude_login_status(&json!({ "claudeAiOauth": oauth }));
    let expected = |login_expires_at: Option<&str>| ClaudeLoginStatus { login_expires_at: login_expires_at.map(str::to_owned), needs_reauth: false };
    assert_eq!(status(oauth.clone()), expected(Some("2026-10-19T12:00:00.000Z")));
    let mut without = oauth.clone();
    without.as_object_mut().unwrap().remove("refreshTokenExpiresAt");
    assert_eq!(status(without), expected(None));
    assert_eq!(status(json!({ "accessToken": "secret", "expiresAt": expires_at })), expected(Some("2026-10-12T12:00:00.000Z")));
    let mut cleared = oauth;
    cleared["accessToken"] = json!("");
    cleared["refreshToken"] = json!("");
    assert!(status(cleared).needs_reauth);
    // NaN and Infinity cannot be in a JSON value here: as `JSON.stringify` has them, they are null.
    for expiry in [json!(f64::NAN), json!(f64::INFINITY), json!(1e30), json!("tomorrow"), Value::Null] {
        assert_eq!(status(json!({ "accessToken": "secret", "expiresAt": expiry })).login_expires_at, None);
    }
    assert_eq!(claude_login_status(&Value::Null), ClaudeLoginStatus { login_expires_at: None, needs_reauth: true });
}

/// codex identity from id_token JWT and account_id
#[test]
fn codex_identity_from_the_id_token_and_account_id() {
    let id = parse_codex_identity(&json!({ "tokens": {
        "access_token": "a",
        "account_id": "acc-123",
        "id_token": jwt(json!({ "email": "me@example.com", "chatgpt_account_id": "ignored-when-account_id-present" }))
    } }));
    assert_eq!(id.email.as_deref(), Some("me@example.com"));
    assert_eq!(id.account_id.as_deref(), Some("acc-123"));
}

/// codex accountId falls back to JWT chatgpt_account_id
#[test]
fn codex_account_id_falls_back_to_the_jwt() {
    let blob = json!({ "tokens": { "access_token": "a", "id_token": jwt(json!({ "email": "e@e.com", "chatgpt_account_id": "from-jwt" })) } });
    assert_eq!(parse_codex_identity(&blob).account_id.as_deref(), Some("from-jwt"));
}

/// codex plan comes from the access token's auth claim, else the id token's
#[test]
fn codex_plan_from_the_auth_claims() {
    let auth = |plan: &str| jwt(json!({ "https://api.openai.com/auth": { "chatgpt_plan_type": plan } }));
    let plan = |tokens: Value| parse_codex_plan(&json!({ "tokens": tokens }));
    assert_eq!(plan(json!({ "access_token": auth("Plus"), "id_token": auth("free") })).as_deref(), Some("plus"));
    assert_eq!(plan(json!({ "access_token": "opaque", "id_token": auth("pro") })).as_deref(), Some("pro"));
    assert_eq!(plan(json!({ "access_token": auth("") })), None);
    assert_eq!(plan(json!({})), None);
}

const GROK_KEY: &str = "https://auth.x.ai::b1a00492-073a-47ea-816f-4c329264a828";

/// detects grok by the issuer::client keyed entry with a key
#[test]
fn grok_is_an_issuer_client_entry_with_a_key() {
    assert_eq!(detect_agent_from_blob(&json!({ GROK_KEY: { "key": "tok", "refresh_token": "r" } })), Some(AgentAccountAgent::Grok));
    // No access token in the entry: not a grok credential.
    assert_eq!(detect_agent_from_blob(&json!({ GROK_KEY: { "refresh_token": "r" } })), None);
}

/// grok identity prefers the auth.x.ai entry and reads email/user_id
#[test]
fn grok_identity_prefers_the_xai_entry() {
    let id = parse_grok_identity(&json!({
        "https://other.example::c1": { "key": "k1", "email": "wrong@example.com" },
        GROK_KEY: { "key": "k2", "email": "me@example.com", "user_id": "u-1" }
    }));
    assert_eq!(id.email.as_deref(), Some("me@example.com"));
    assert_eq!(id.user_id.as_deref(), Some("u-1"));
    assert_eq!(parse_grok_identity(&json!({ "foo": 1 })).email, None);
}
