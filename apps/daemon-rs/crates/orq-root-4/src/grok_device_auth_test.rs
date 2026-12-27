//! Port of apps/daemon/src/grok-device-auth.test.ts
use crate::agent_account_identity::agent_account_identity_test::jwt;
use crate::grok_device_auth::{GrokDeviceTokens, grok_auth_json_from_device_tokens};
use rt::date;
use serde_json::json;

const GROK_ENTRY_KEY: &str = "https://auth.x.ai::b1a00492-073a-47ea-816f-4c329264a828";

/// device tokens become a CLI-shaped auth.json with identity from the id_token
#[test]
fn device_tokens_become_a_cli_shaped_auth_json() {
    let now = date::parse_ms("2026-08-06T12:00:00Z").unwrap();
    let tokens = GrokDeviceTokens {
        access_token: "at".into(),
        refresh_token: "rt".into(),
        expires_in: Some(21600.0),
        id_token: Some(jwt(json!({ "email": "me@example.com", "sub": "user-1" }))),
    };
    let native = grok_auth_json_from_device_tokens(&tokens, now).unwrap();
    let entry = &native[GROK_ENTRY_KEY];
    assert_eq!(entry["key"], "at");
    assert_eq!(entry["refresh_token"], "rt");
    assert_eq!(entry["auth_mode"], "oidc");
    assert_eq!(entry["email"], "me@example.com");
    assert_eq!(entry["user_id"], "user-1");
    assert_eq!(entry["expires_at"], date::iso(now + 21_600_000));
    assert_eq!(entry["create_time"], date::iso(now));
}

/// identity is optional: no id_token still yields an importable credential
#[test]
fn identity_is_optional() {
    let tokens = GrokDeviceTokens { access_token: "at".into(), refresh_token: "rt".into(), expires_in: None, id_token: None };
    let native = grok_auth_json_from_device_tokens(&tokens, 0).unwrap();
    let entry = &native[GROK_ENTRY_KEY];
    assert_eq!(entry["key"], "at");
    assert_eq!(entry.get("email"), None);
    assert_eq!(entry.get("expires_at"), None);
}
