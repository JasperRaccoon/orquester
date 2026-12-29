//! Port of apps/daemon/src/usage-sources.check.ts
//!
//! Each source prefers its CLI's own home override (`CLAUDE_CONFIG_DIR`, `CODEX_HOME`, `GROK_HOME`) over `userhome`, as the CLI
//! itself does. An agent session sets them to a real account's home: every case builds its own homes and clears the overrides first.
use crate::usage_sources::{
    ClaudeSourceOptions, CodexSourceOptions, GrokSourceOptions, create_claude_source, create_codex_source, create_grok_source,
};
use orq_api_5::api_pkg::{AgentUsage, UsageWindow};
use rt::fetch::{FetchOverrideGuard, Headers, RequestInit, Response, ResponseInit, fetch_fn, override_fetch};
use rt::fs::{FileTime, sync};
use rt::json::{Value, stringify, to_value};
use rt::testing::{TempDir, temp_dir};
use rt::{date, env};
use serde_json::json;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

fn now() -> i64 {
    date::parse_ms("2026-07-07T08:00:00Z").unwrap()
}
fn clear_overrides() {
    for name in ["CLAUDE_CONFIG_DIR", "CODEX_HOME", "GROK_HOME"] {
        env::delete(name);
    }
}
fn json_res(status: u16, body: Value, headers: &[(&str, &str)]) -> Response {
    Response::new(body.to_string(), ResponseInit { status, headers: headers.to_vec().into(), ..Default::default() }).unwrap()
}
fn answer(respond: impl Fn(&str, &RequestInit) -> Response + 'static) -> FetchOverrideGuard {
    override_fetch(fetch_fn(move |url, init| {
        let response = respond(&url, &init);
        async move { Ok(response) }
    }))
}
fn percent(window: &Option<UsageWindow>) -> Option<f64> {
    window.as_ref().map(|window| window.percent)
}
fn set_time(file: &str, ms: i64) {
    sync::utimes(file, FileTime::date(ms), FileTime::date(ms)).unwrap();
}

async fn claude(userhome: &TempDir, claude_home: Option<String>) -> Option<AgentUsage> {
    let opts = ClaudeSourceOptions { userhome: userhome.path().into(), now: Rc::new(now), claude_home, logger: None, state: None };
    create_claude_source(opts).read().await.unwrap()
}
async fn codex(userhome: &TempDir, codex_home: Option<String>) -> Option<AgentUsage> {
    let opts = CodexSourceOptions { userhome: userhome.path().into(), now: Rc::new(now), codex_home, shared_sessions: None, logger: None };
    create_codex_source(opts)().await.unwrap()
}

/// claudeTests: a 429 with no prior good reading must NOT read as "not logged in"; no credentials do
#[rt::test]
async fn a_429_is_not_signed_out() {
    clear_overrides();
    let home = temp_dir("usage-claude-");
    let oauth =
        json!({ "accessToken": "tok", "expiresAt": now() + 3_600_000, "subscriptionType": "max", "rateLimitTier": "default_claude_max_20x" });
    home.write(".claude/.credentials.json", json!({ "claudeAiOauth": oauth }).to_string());
    let limited = answer(|_, _| json_res(429, json!({ "error": "rate_limited" }), &[("retry-after", "600")]));
    let usage = claude(&home, None).await.expect("429 must return an agent, not null");
    assert_eq!(usage.id, "claude");
    assert!(usage.available, "still signed in despite 429");
    assert!(usage.stale);
    assert_eq!(usage.plan.as_deref(), Some("Max 20x"), "plan derived from creds without a fetch");
    assert_eq!(usage.session, None, "no number yet");
    drop(limited);

    // No creds file: genuinely not logged in (the widget shows "not logged in").
    let _ok = answer(|_, _| json_res(200, json!({}), &[]));
    assert_eq!(claude(&temp_dir("usage-empty-"), None).await, None, "no creds");
}

/// codexTests: the log-scrape fallback
#[rt::test]
async fn codex_falls_back_to_the_rollout_logs() {
    clear_overrides();
    let home = temp_dir("usage-codex-");
    home.write(".codex/auth.json", json!({ "auth_mode": "chatgpt", "tokens": { "access_token": "tok" } }).to_string());
    let day = ".codex/sessions/2026/07/07";
    let limits = json!({
        "limit_id": "codex",
        "plan_type": "pro",
        "primary": { "used_percent": 3, "window_minutes": 300, "resets_at": (now() + 3_600_000) / 1000 },
        "secondary": { "used_percent": 37, "window_minutes": 10080, "resets_at": (now() + 7 * 86_400_000) / 1000 }
    });
    let count = format!("{}\n", json!({ "type": "event_msg", "payload": { "type": "token_count", "rate_limits": limits } }));
    // An older file WITH a real token_count, a newer one with none: a brand-new session.
    let older = home.write(&format!("{day}/rollout-2026-07-07T06-00-00-aaaa.jsonl"), &count);
    let meta = format!("{}\n", json!({ "type": "session_meta", "payload": {} }));
    let newer = home.write(&format!("{day}/rollout-2026-07-07T07-30-00-bbbb.jsonl"), meta);
    set_time(&older, now() - 3_600_000);
    set_time(&newer, now() - 60_000);

    // REGRESSION: with the wham endpoint unavailable (5xx), the log-scrape fallback must still fall back from the empty newest file to
    // the older one with data, not null.
    let _down = answer(|_, _| json_res(500, json!({}), &[]));
    let usage = codex(&home, None).await.expect("must fall back to the older file with data, not null");
    assert!(usage.available);
    assert_eq!((percent(&usage.session), percent(&usage.weekly)), (Some(3.0), Some(37.0)));
    assert_eq!(usage.plan.as_deref(), Some("Pro"));
    assert!(usage.as_of.is_some(), "codex reading stamps asOf");

    // API-key mode: no subscription quota to read.
    home.write(".codex/auth.json", json!({ "OPENAI_API_KEY": "sk-x" }).to_string());
    assert_eq!(codex(&home, None).await, None, "api-key mode");

    // REGRESSION: auth.json missing (or no access_token) must NOT return null: usage rendered purely from rollout token_count
    // events must still fall back to the log-scrape reading.
    let no_auth = temp_dir("usage-codex-noauth-");
    set_time(&no_auth.write(&format!("{day}/rollout-2026-07-07T06-00-00-cccc.jsonl"), &count), now() - 3_600_000);
    let scraped = codex(&no_auth, None).await.expect("missing auth.json must fall back to rollout log scrape, not null");
    assert!(scraped.available);
    assert_eq!((percent(&scraped.session), percent(&scraped.weekly)), (Some(3.0), Some(37.0)));
    no_auth.write(".codex/auth.json", json!({ "tokens": {} }).to_string());
    let scraped = codex(&no_auth, None).await.expect("auth.json without access_token must fall back to rollout log scrape, not null");
    assert_eq!(percent(&scraped.session), Some(3.0));
}

fn managed_auth(key: &str, email: &str, user_id: &str, expires_at: &str) -> String {
    json!({ "https://auth.x.ai::client-1": { "key": key, "auth_mode": "oidc", "email": email, "user_id": user_id, "expires_at": expires_at } }).to_string()
}
fn billing(percent: f64) -> Response {
    let period = json!({ "type": "USAGE_PERIOD_TYPE_WEEKLY", "end": "2026-07-12T00:00:00Z" });
    json_res(200, json!({ "config": { "creditUsagePercent": percent, "currentPeriod": period } }), &[])
}

/// grokTests: billing off the managed or the CLI's own credential
#[rt::test]
async fn grok_billing() {
    clear_overrides();
    let base = temp_dir("usage-grok-");
    let account = base.join("acct-b/auth.json");
    let source = |grok_home: String, auth_file: Option<String>| create_grok_source(GrokSourceOptions { grok_home, auth_file, now: Rc::new(now), logger: None });
    let managed = || source(base.join(".grok"), Some(account.clone()));

    // No credential anywhere: "not linked".
    let _any = answer(|_, _| billing(1.0));
    assert_eq!(managed()().await.unwrap(), None);

    // The selected managed account supplies billing identity; neither its token nor user id may reach the public payload.
    base.write("acct-b/auth.json", managed_auth("SECRET-TOK", "user@example.com", "uid-1", "2026-07-07T09:00:00Z"));
    let seen = Rc::new(RefCell::new(Vec::<(String, Headers)>::new()));
    let log = seen.clone();
    let _billing = answer(move |url, init| {
        log.borrow_mut().push((url.to_owned(), Headers::new(init.headers.clone()).unwrap()));
        billing(22.4)
    });
    let usage = managed()().await.unwrap().unwrap();
    assert_eq!(usage.id, "grok");
    assert_eq!((percent(&usage.session), percent(&usage.weekly)), (None, Some(22.4)));
    // Email from the managed home becomes a labeled account row (matches Claude/Codex panel).
    let accounts = usage.accounts.as_deref().unwrap();
    assert_eq!(accounts.len(), 1);
    assert_eq!((accounts[0].label.as_deref(), percent(&accounts[0].weekly)), (Some("user@example.com"), Some(22.4)));
    {
        let seen = seen.borrow();
        let (url, headers) = &seen[0];
        assert!(url.contains("/billing"), "goes straight to billing when the file carries a user id");
        assert_eq!(headers.get("x-userid"), Some("uid-1"));
        assert_eq!(headers.get("Authorization"), Some("Bearer SECRET-TOK"));
        assert_eq!(headers.get("x-grok-client-identifier"), Some("grok-shell"));
    }
    let payload = stringify(&to_value(&usage));
    assert!(!payload.contains("SECRET-TOK"), "token must never reach the usage payload");
    assert!(!payload.contains("uid-1"), "credential identity must never reach the usage payload");

    // Expired stamp: signed-in/stale, NO fetch (the accounts refresher refreshes, never us).
    let expired_dir = temp_dir("usage-grok-expired-");
    let expired_auth = expired_dir.write("auth.json", managed_auth("SECRET-TOK", "user@example.com", "uid-1", "2026-07-07T07:00:00Z"));
    let fetches = Rc::new(Cell::new(0));
    let count = fetches.clone();
    let _counted = answer(move |_, _| {
        count.set(count.get() + 1);
        billing(1.0)
    });
    let expired = source(expired_dir.join("no-cli"), Some(expired_auth))().await.unwrap().expect("expired credential is still linked, not null");
    assert_eq!(fetches.get(), 0, "expired token must not be sent upstream");
    assert!(expired.stale);

    // 429: backoff with last-good served stale; no second fetch.
    let calls = Rc::new(Cell::new(0));
    let count = calls.clone();
    let _limited = answer(move |_, _| {
        count.set(count.get() + 1);
        if count.get() == 1 { billing(50.0) } else { json_res(429, json!({}), &[("retry-after", "600")]) }
    });
    let limited = managed();
    assert_eq!(percent(&limited().await.unwrap().unwrap().weekly), Some(50.0));
    let stale = limited().await.unwrap().unwrap();
    assert!(stale.stale);
    assert_eq!(percent(&stale.weekly), Some(50.0), "last-good carried through the 429");
    let row = &stale.accounts.as_deref().unwrap()[0];
    assert_eq!((row.stale, percent(&row.weekly)), (true, Some(50.0)), "the account row says so too");
    let stale = limited().await.unwrap().unwrap();
    assert_eq!(calls.get(), 2, "backed off after the 429");
    assert!(stale.stale);

    // grok CLI auth.json fallback (no managed home): userId resolved via /user once.
    let cli = temp_dir("usage-grok-cli-");
    let entry = json!({ "key": "CLI-TOK", "auth_mode": "oidc", "expires_at": "2026-07-07T09:00:00Z" });
    cli.write(".grok/auth.json", json!({ "https://auth.x.ai::client-1": entry }).to_string());
    let seen = Rc::new(RefCell::new(Vec::<String>::new()));
    let log = seen.clone();
    let _cli = answer(move |url, _| {
        log.borrow_mut().push(url.to_owned());
        if url.contains("/user") { json_res(200, json!({ "userId": "uid-9" }), &[]) } else { billing(3.0) }
    });
    let cli_source = source(cli.join(".grok"), None);
    assert_eq!(percent(&cli_source().await.unwrap().unwrap().weekly), Some(3.0));
    assert!(seen.borrow()[0].contains("/user"), "missing user id is resolved via /user first");
    cli_source().await.unwrap();
    assert_eq!(seen.borrow().iter().filter(|url| url.contains("/user")).count(), 1, "resolved user id is cached");
}

/// homeOverrideTests: CLAUDE_CONFIG_DIR / CODEX_HOME win over `userhome`, and an explicit `claudeHome` / `codexHome` over both
#[rt::test]
async fn home_overrides() {
    clear_overrides();
    let empty = temp_dir("usage-override-empty-");
    let claude_dir = temp_dir("usage-override-claude-");
    let oauth = json!({ "accessToken": "tok", "expiresAt": now() - 1, "subscriptionType": "pro" });
    claude_dir.write(".credentials.json", json!({ "claudeAiOauth": oauth }).to_string());
    let codex_dir = temp_dir("usage-override-codex-");
    codex_dir.write("auth.json", json!({ "OPENAI_API_KEY": "sk-x" }).to_string());
    let codex_logs = temp_dir("usage-override-codex-logs-");
    let limits = json!({ "limit_id": "codex", "plan_type": "plus", "primary": { "used_percent": 9, "window_minutes": 300 } });
    let count = json!({ "type": "event_msg", "payload": { "type": "token_count", "rate_limits": limits } });
    set_time(&codex_logs.write("sessions/2026/07/07/rollout-2026-07-07T06-00-00-dddd.jsonl", format!("{count}\n")), now() - 60_000);

    env::set("CLAUDE_CONFIG_DIR", claude_dir.path());
    let ok = answer(|_, _| json_res(200, json!({}), &[]));
    let via_env = claude(&empty, None).await.unwrap();
    assert_eq!(via_env.plan.as_deref(), Some("Pro"), "CLAUDE_CONFIG_DIR wins over userhome, as the CLI reads it");
    assert_eq!(claude(&empty, Some(empty.join(".claude"))).await, None, "an explicit claudeHome wins over CLAUDE_CONFIG_DIR");
    drop(ok);

    let _down = answer(|_, _| json_res(500, json!({}), &[]));
    env::set("CODEX_HOME", codex_logs.path());
    let via_env = codex(&empty, None).await.unwrap();
    assert_eq!(percent(&via_env.session), Some(9.0), "CODEX_HOME wins over userhome, as the CLI reads it");
    env::set("CODEX_HOME", codex_dir.path());
    let pinned = codex(&empty, Some(codex_logs.path().into())).await.unwrap();
    assert_eq!(percent(&pinned.session), Some(9.0), "an explicit codexHome wins over CODEX_HOME");
    clear_overrides();
}
