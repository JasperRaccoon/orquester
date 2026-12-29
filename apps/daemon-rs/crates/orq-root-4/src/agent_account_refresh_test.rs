//! Port of apps/daemon/src/agent-account-refresh.test.ts
use crate::agent_account_refresh::{
    ClaudeRefreshedTokens, CodexRefreshedTokens, merge_claude_refreshed_creds, merge_codex_refreshed_tokens, refresh_claude_token, refresh_codex_token,
    select_accounts_to_refresh, select_held_accounts_to_refresh,
};
use indexmap::{IndexMap, IndexSet};
use orq_config_3::config_pkg::AgentAccountAgent::{self, Claude, Codex, Grok};
use orq_config_3::config_pkg::AgentAccountRecord;
use rt::fetch::{FetchOverrideGuard, Response, fetch_fn, override_fetch};
use rt::json::Value;
use serde_json::json;

fn rec(id: &str, agent: AgentAccountAgent) -> AgentAccountRecord {
    AgentAccountRecord {
        id: id.into(),
        agent,
        label: id.into(),
        email: None,
        plan: None,
        needs_reauth: false,
        created_at: "t".into(),
        imported_at: "t".into(),
        extra: Default::default(),
    }
}
fn set(ids: &[&str]) -> IndexSet<String> {
    ids.iter().map(|id| (*id).to_owned()).collect()
}
fn map(expiries: &[(&str, Option<i64>)]) -> IndexMap<String, Option<i64>> {
    expiries.iter().map(|(id, at)| ((*id).to_owned(), *at)).collect()
}
fn sorted_ids<'a>(picked: impl IntoIterator<Item = &'a AgentAccountRecord>) -> Vec<&'a str> {
    let mut ids: Vec<_> = picked.into_iter().map(|account| account.id.as_str()).collect();
    ids.sort_unstable();
    ids
}
fn answer(status: u16, body: Value) -> FetchOverrideGuard {
    override_fetch(fetch_fn(move |_, _| {
        let response = Response::from_json(&body, status);
        async move { response }
    }))
}

/// selects idle accounts with soon/unknown expiry, skips live and far-future
#[test]
fn selects_idle_accounts_about_to_expire() {
    let now = 1_000_000;
    let accounts = [rec("live", Claude), rec("soon", Claude), rec("far", Claude), rec("unknown", Claude)];
    let expiries = map(&[("live", Some(now + 60_000)), ("soon", Some(now + 60_000)), ("far", Some(now + 3_600_000)), ("unknown", None)]);
    let picked = select_accounts_to_refresh(&accounts, &set(&["live"]), &expiries, now, 900_000);
    assert_eq!(sorted_ids(&picked), ["soon", "unknown"]);
}

/// held accounts are renewed ahead of their CLI: inside the held margin and above the floor, known expiry only
#[test]
fn held_accounts_are_renewed_ahead_of_their_cli() {
    let now = 1_000_000;
    let accounts =
        [rec("idle", Claude), rec("codex", Codex), rec("grok", Grok), rec("floor", Claude), rec("spent", Codex), rec("far", Claude), rec("unknown", Claude)];
    let held = set(&["codex", "grok", "floor", "spent", "far", "unknown"]);
    let expiries = map(&[
        ("idle", Some(now + 40 * 60_000)),
        ("codex", Some(now + 40 * 60_000)),
        ("grok", Some(now + 85 * 60_000)),
        ("floor", Some(now + 10 * 60_000)),
        ("spent", Some(now - 60_000)),
        ("far", Some(now + 85 * 60_000 + 1)),
        ("unknown", None),
    ]);
    assert_eq!(sorted_ids(&select_held_accounts_to_refresh(&accounts, &held, &expiries, now)), ["codex", "grok"]);
}

/// An expiry off the end of the clock (the credential file holds any number) is a passed one.
#[test]
fn a_held_expiry_off_the_clock_is_not_due() {
    let expiries = map(&[("odd", Some(i64::MIN))]);
    assert_eq!(select_held_accounts_to_refresh(&[rec("odd", Claude)], &set(&["odd"]), &expiries, 1_000_000), []);
}

/// mergeClaudeRefreshedCreds preserves other fields
#[test]
fn a_claude_refresh_preserves_other_fields() {
    let merged = merge_claude_refreshed_creds(
        &json!({ "claudeAiOauth": { "accessToken": "old", "refreshToken": "oldr", "expiresAt": 1, "scopes": ["a"], "subscriptionType": "max" } }),
        &ClaudeRefreshedTokens { access_token: "new".into(), refresh_token: "newr".into(), expires_at: Some(2.0), expires_in: None },
        rt::date::now(),
    );
    let expected = json!({ "accessToken": "new", "refreshToken": "newr", "expiresAt": 2, "scopes": ["a"], "subscriptionType": "max" });
    assert_eq!(merged["claudeAiOauth"], expected);
}

/// mergeClaudeRefreshedCreds converts expires_in to an absolute expiresAt (ms)
#[test]
fn expires_in_becomes_an_absolute_expires_at() {
    let merged = merge_claude_refreshed_creds(
        &json!({ "claudeAiOauth": { "accessToken": "old", "expiresAt": 1 } }),
        &ClaudeRefreshedTokens { access_token: "a".into(), refresh_token: "r".into(), expires_at: None, expires_in: Some(3600.0) },
        1_000,
    );
    assert_eq!(merged["claudeAiOauth"]["expiresAt"], json!(1_000 + 3_600_000));
}

/// refreshClaudeToken maps a 200 body
#[rt::test]
async fn refresh_claude_token_maps_a_200() {
    let _fetch = answer(200, json!({ "access_token": "A", "refresh_token": "R", "expires_in": 3600 }));
    let tokens = refresh_claude_token("r").await.unwrap().unwrap();
    assert_eq!((tokens.access_token.as_str(), tokens.refresh_token.as_str(), tokens.expires_in), ("A", "R", Some(3600.0)));
}

/// An answer whose `expires_at` is null (and that has no `expires_in`) leaves the expiry unknown, not long passed.
#[rt::test]
async fn a_null_expires_at_is_an_unknown_expiry() {
    let _fetch = answer(200, json!({ "access_token": "A", "refresh_token": "R", "expires_at": null }));
    let tokens = refresh_claude_token("r").await.unwrap().unwrap();
    let merged = merge_claude_refreshed_creds(&json!({ "claudeAiOauth": { "expiresAt": 1 } }), &tokens, 1_000);
    assert_eq!(merged["claudeAiOauth"], json!({ "expiresAt": null, "accessToken": "A", "refreshToken": "R" }));
}

/// refreshClaudeToken flags invalid_grant
#[rt::test]
async fn refresh_claude_token_flags_invalid_grant() {
    let _fetch = answer(400, json!({ "error": "invalid_grant" }));
    assert!(refresh_claude_token("r").await.unwrap().unwrap_err().invalid_grant);
}

/// refreshCodexToken flags invalid_grant
#[rt::test]
async fn refresh_codex_token_flags_invalid_grant() {
    let _fetch = answer(400, json!({ "error": "invalid_grant" }));
    assert!(refresh_codex_token("r").await.unwrap().unwrap_err().invalid_grant);
}

/// mergeCodexRefreshedTokens preserves account_id and overwrites tokens
#[test]
fn a_codex_refresh_preserves_the_account_id() {
    let merged = merge_codex_refreshed_tokens(
        &json!({ "tokens": { "access_token": "old", "refresh_token": "oldr", "id_token": "oldi", "account_id": "acc" }, "OPENAI_API_KEY": null }),
        &CodexRefreshedTokens { access_token: "new".into(), refresh_token: "newr".into(), id_token: Some("newi".into()) },
    );
    let tokens = json!({ "access_token": "new", "refresh_token": "newr", "id_token": "newi", "account_id": "acc" });
    assert_eq!(merged["tokens"], tokens);
    assert_eq!(merged.get("OPENAI_API_KEY"), Some(&Value::Null));
}

/// a Codex answer whose id_token is null keeps the stored id token
#[rt::test]
async fn a_null_id_token_keeps_the_stored_one() {
    let _fetch = answer(200, json!({ "access_token": "new", "refresh_token": "newr", "id_token": null }));
    let tokens = refresh_codex_token("r").await.unwrap().unwrap();
    let merged = merge_codex_refreshed_tokens(&json!({ "tokens": { "access_token": "old", "refresh_token": "oldr", "id_token": "oldi" } }), &tokens);
    assert_eq!(merged["tokens"], json!({ "access_token": "new", "refresh_token": "newr", "id_token": "oldi" }));
}
