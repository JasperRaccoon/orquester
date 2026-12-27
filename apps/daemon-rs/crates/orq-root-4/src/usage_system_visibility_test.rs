//! Port of apps/daemon/src/usage-system-visibility.test.ts
use crate::usage_sources::{ShouldHideSystemUsageOptions, should_hide_system_usage};
use orq_config_3::config_pkg::AgentAccountAgent::{Claude, Codex};
use rt::json::{Value, stringify};
use rt::testing::{TempDir, temp_dir};
use rt::{base64, date};
use serde_json::json;

fn now() -> i64 {
    date::parse_ms("2026-08-05T12:00:00Z").unwrap()
}
fn past() -> i64 {
    now() - 60_000
}
fn future() -> i64 {
    now() + 60 * 60_000
}
fn fake_jwt(claims: Value) -> String {
    let b64 = |value: &Value| base64::encode_url(stringify(value));
    format!("{}.{}.sig", b64(&json!({ "alg": "none" })), b64(&claims))
}

async fn hides_claude(expires_at: i64) -> bool {
    let dir = temp_dir("orq-usage-vis-");
    dir.write(".claude/.credentials.json", json!({ "claudeAiOauth": { "accessToken": "tok", "expiresAt": expires_at } }).to_string());
    let opts = ShouldHideSystemUsageOptions { userhome: dir.path().into(), now: now(), claude_home: Some(dir.join(".claude")), ..Default::default() };
    should_hide_system_usage(Claude, &opts).await
}

#[derive(Default)]
struct Auth {
    account_id: Option<&'static str>,
    email: Option<&'static str>,
    expires_at: Option<i64>,
}
fn write_codex_auth(dir: &TempDir, home: &str, auth: Auth) {
    let mut tokens = json!({ "access_token": fake_jwt(json!({ "exp": auth.expires_at.unwrap_or_else(future) / 1000 })) });
    if let Some(id) = auth.account_id {
        tokens["account_id"] = json!(id);
    }
    if let Some(email) = auth.email {
        tokens["id_token"] = json!(fake_jwt(json!({ "email": email })));
    }
    dir.write(&format!("{home}/auth.json"), json!({ "tokens": tokens }).to_string());
}
async fn hides_codex(system: Auth, managed: Auth) -> bool {
    let dir = temp_dir("orq-usage-vis-");
    write_codex_auth(&dir, ".codex", system);
    write_codex_auth(&dir, "managed-home", managed);
    let opts = ShouldHideSystemUsageOptions {
        userhome: dir.path().into(),
        now: now(),
        codex_home: Some(dir.join(".codex")),
        managed_homes: vec![dir.join("managed-home")],
        ..Default::default()
    };
    should_hide_system_usage(Codex, &opts).await
}

/// claude: expired system credentials hide the System row
#[rt::test]
async fn expired_claude_credentials_hide_the_row() {
    assert!(hides_claude(past()).await);
}

/// claude: unexpired system credentials keep the System row
#[rt::test]
async fn unexpired_claude_credentials_keep_the_row() {
    assert!(!hides_claude(future()).await);
}

/// codex: system account matching a managed account_id hides the System row
#[rt::test]
async fn a_codex_account_id_also_managed_hides_the_row() {
    let auth = || Auth { account_id: Some("acc-1"), ..Default::default() };
    assert!(hides_codex(auth(), auth()).await);
}

/// codex: system account matching a managed email (no account_id) hides the System row
#[rt::test]
async fn a_codex_email_also_managed_hides_the_row() {
    let auth = || Auth { email: Some("dev@example.com"), ..Default::default() };
    assert!(hides_codex(auth(), auth()).await);
}

/// codex: a distinct, unexpired system account keeps the System row
#[rt::test]
async fn a_distinct_codex_account_keeps_the_row() {
    let system = Auth { account_id: Some("acc-sys"), email: Some("sys@example.com"), ..Default::default() };
    let managed = Auth { account_id: Some("acc-other"), email: Some("other@example.com"), ..Default::default() };
    assert!(!hides_codex(system, managed).await);
}

/// codex: an expired system token hides the System row even with a distinct identity
#[rt::test]
async fn an_expired_codex_token_hides_the_row() {
    let system = Auth { account_id: Some("acc-sys"), expires_at: Some(past()), ..Default::default() };
    assert!(hides_codex(system, Auth { account_id: Some("acc-other"), ..Default::default() }).await);
}

/// codex: missing auth.json does not hide (source already reports null/scrape)
#[rt::test]
async fn a_missing_codex_auth_does_not_hide() {
    let dir = temp_dir("orq-usage-vis-");
    let opts = ShouldHideSystemUsageOptions { userhome: dir.path().into(), now: now(), codex_home: Some(dir.join(".codex")), ..Default::default() };
    assert!(!should_hide_system_usage(Codex, &opts).await);
}
