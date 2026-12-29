//! Port of apps/daemon/src/usage-sources.test.ts
use crate::usage_sources::{CodexSourceOptions, GrokSourceOptions, UsageSource, create_codex_source, create_grok_source};
use orq_api_5::api_pkg::AgentUsage;
use rt::date;
use rt::fetch::{FetchOverrideGuard, Response, ResponseInit, fetch_fn, override_fetch};
use rt::fs::{FileTime, sync};
use rt::testing::{TempDir, temp_dir};
use serde_json::{Value, json};
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::Rc;

fn now() -> i64 {
    date::parse_ms("2026-10-25T00:00:00Z").unwrap()
}
fn token_count(percent: i64) -> String {
    let limits = json!({ "primary": { "used_percent": percent, "window_minutes": 300, "resets_at": now() / 1000 + 3600 } });
    json!({ "type": "event_msg", "payload": { "type": "token_count", "rate_limits": limits } }).to_string()
}

struct Fixture {
    home: TempDir,
    path: String,
    source: UsageSource,
}
fn fixture(text: impl AsRef<[u8]>) -> Fixture {
    let home = temp_dir("codex-usage-tail-");
    let path = home.write("sessions/rollout-current.jsonl", text);
    let source = create_codex_source(CodexSourceOptions {
        userhome: home.path().into(),
        codex_home: Some(home.path().into()),
        now: Rc::new(now),
        shared_sessions: None,
        logger: None,
    });
    Fixture { home, path, source }
}
impl Fixture {
    async fn read(&self) -> Option<AgentUsage> {
        (self.source)().await.unwrap()
    }
    async fn session_percent(&self) -> Option<f64> {
        self.read().await.and_then(|usage| usage.session).map(|window| window.percent)
    }
}

/// Codex fallback finds a reading before multiple chunks of newer non-usage events
#[rt::test]
async fn finds_a_reading_before_chunks_of_newer_events() {
    let noise = json!({ "type": "response_item", "payload": { "text": "tool result".repeat(200) } });
    let w = fixture(format!("{}\r\n{}\r\n{}\r\n{{unfinished", token_count(10), token_count(12), format!("{noise}\r\n").repeat(200)));
    assert_eq!(w.session_percent().await, Some(12.0));
}

/// Codex fallback handles a long token-count record with a split UTF-8 plan
#[rt::test]
async fn a_long_record_with_a_split_utf8_plan() {
    let record = json!({
        "type": "event_msg",
        "ignored": "🦝".repeat(80_000),
        "payload": { "type": "token_count", "rate_limits": { "primary": { "used_percent": 42 }, "plan_type": "pro🦝" } }
    })
    .to_string();
    let split = record.rfind('🦝').unwrap() + 2;
    let text = format!("{record}\n{}", "x".repeat(64 * 1024 + split - record.len() - 1));
    let reading = fixture(text).read().await.unwrap();
    assert_eq!(reading.plan.as_deref(), Some("Pro🦝"));
    assert_eq!(reading.session.unwrap().percent, 42.0);
}

/// Codex fallback preserves the newest matching event even when its rate limits are unusable
#[rt::test]
async fn the_newest_event_counts_even_unusable() {
    let invalid = json!({ "type": "event_msg", "payload": { "type": "token_count", "rate_limits": { "unexpected": true } } });
    let w = fixture(format!("{}\n{invalid}\n", token_count(7)));
    assert_eq!(w.read().await, None, "an older reading in the same rollout must not replace the newest matching event");
    w.home.write("auth.json", json!({ "auth_mode": "chatgpt" }).to_string());
    assert_eq!(w.read().await, Some(AgentUsage { id: "codex".into(), available: true, stale: true, ..Default::default() }));
    let older = w.home.write("sessions/rollout-older.jsonl", format!("{}\n", token_count(19)));
    let at = FileTime::date;
    sync::utimes(&older, at(now() - 3_600_000), at(now() - 3_600_000)).unwrap();
    sync::utimes(&w.path, at(now()), at(now())).unwrap();
    assert_eq!(w.session_percent().await, Some(19.0), "the existing fallback to the next rollout still applies");
}

/// The endpoint's answer: one weekly window, resetting two days after `now()`.
fn wham(percent: i64) -> Value {
    json!({ "rate_limit": { "primary_window": { "used_percent": percent, "limit_window_seconds": 604_800, "reset_at": now() / 1000 + 2 * 86_400 } } })
}
fn login() -> String {
    json!({ "tokens": { "access_token": "tok" } }).to_string()
}
/// Answer each request with the next of these; a 503 for `None` and past the last.
fn answers(answers: impl IntoIterator<Item = Option<Value>>) -> FetchOverrideGuard {
    let answers = RefCell::new(answers.into_iter().collect::<VecDeque<_>>());
    override_fetch(fetch_fn(move |_, _| {
        let (status, body) = answers.borrow_mut().pop_front().flatten().map_or((503, Value::Null), |body| (200, body));
        async move { Response::new(body.to_string(), ResponseInit { status, ..Default::default() }) }
    }))
}
fn weekly(usage: &AgentUsage) -> Option<f64> {
    usage.weekly.as_ref().map(|window| window.percent)
}

/// Codex logs shared with other accounts are never read as this account's quota: its own last answer is
#[rt::test]
async fn shared_logs_are_no_reading_of_this_account() {
    let w = fixture(format!("{}\n", token_count(95)));
    w.home.write("auth.json", login());
    let clock = Rc::new(Cell::new(now()));
    let time = clock.clone();
    let source = create_codex_source(CodexSourceOptions {
        userhome: w.home.path().into(),
        codex_home: Some(w.home.path().into()),
        now: Rc::new(move || time.get()),
        shared_sessions: Some(Rc::new(|| true)),
        logger: None,
    });
    let _answers = answers([None, Some(wham(20))]);
    assert_eq!(source().await.unwrap(), Some(AgentUsage { id: "codex".into(), available: true, stale: true, ..Default::default() }));
    clock.set(clock.get() + 60_000);
    let answered = source().await.unwrap().unwrap();
    assert_eq!(weekly(&answered), Some(20.0));
    clock.set(clock.get() + 60_000);
    assert_eq!(source().await.unwrap(), Some(AgentUsage { stale: true, ..answered }));
    clock.set(clock.get() + 3 * 86_400_000);
    assert_eq!(source().await.unwrap().unwrap().weekly, None, "past its reset the last answer is no quota");
}

/// a Codex reading off the logs is dated when it was logged, and gives way to a newer answer of the endpoint
#[rt::test]
async fn a_logged_reading_is_dated_when_it_was_logged() {
    let logged = |at: i64| {
        let mut line: Value = serde_json::from_str(&token_count(40)).unwrap();
        line["timestamp"] = date::iso(at).into();
        format!("{line}\n")
    };
    let w = fixture(logged(now() - 3 * 3_600_000));
    let old = w.read().await.unwrap();
    assert_eq!((old.session.map(|window| window.percent), old.stale, old.as_of.as_deref()), (Some(40.0), true, Some("2026-10-24T21:00:00.000Z")));
    sync::write_file(&w.path, logged(now() - 60_000)).unwrap();
    let recent = w.read().await.unwrap();
    assert_eq!((recent.stale, recent.as_of.as_deref()), (false, Some("2026-10-24T23:59:00.000Z")));

    w.home.write("auth.json", login());
    let _answers = answers([Some(wham(20))]);
    assert_eq!(weekly(&w.read().await.unwrap()), Some(20.0));
    let after = w.read().await.unwrap();
    assert_eq!((weekly(&after), after.stale), (Some(20.0), true));
}

/// a last known Grok reading past its reset shows no quota on its account row either
#[rt::test]
async fn an_expired_grok_reading_shows_no_quota_on_its_row() {
    let home = temp_dir("grok-usage-");
    home.write("auth.json", json!({ "https://auth.x.ai::c": { "key": "tok", "user_id": "u", "email": "user@example.com" } }).to_string());
    let clock = Rc::new(Cell::new(now()));
    let time = clock.clone();
    let source =
        create_grok_source(GrokSourceOptions { grok_home: home.path().into(), auth_file: None, now: Rc::new(move || time.get()), logger: None });
    let _answers = answers([Some(json!({ "config": { "creditUsagePercent": 100, "currentPeriod": { "end": "2026-10-25T01:00:00Z" } } }))]);
    let row = async || source().await.unwrap().unwrap().accounts.unwrap().remove(0);
    assert_eq!(row().await.weekly.unwrap().percent, 100.0);
    clock.set(clock.get() + 2 * 3_600_000);
    let row = row().await;
    assert_eq!((row.label.as_deref(), row.stale, row.weekly), (Some("user@example.com"), true, None));
}

/// the last answer for one login is not served for the login that replaced it
#[rt::test]
async fn a_last_answer_is_not_served_for_another_login() {
    let home = temp_dir("usage-relogin-");
    let billing = json!({ "config": { "creditUsagePercent": 20, "currentPeriod": { "end": "2026-10-27T00:00:00Z" } } });
    let _answers = answers([Some(wham(20)), None, Some(billing), None]);
    let codex = create_codex_source(CodexSourceOptions {
        userhome: home.path().into(),
        codex_home: Some(home.path().into()),
        now: Rc::new(now),
        shared_sessions: None,
        logger: None,
    });
    let grok = create_grok_source(GrokSourceOptions { grok_home: home.path().into(), auth_file: None, now: Rc::new(now), logger: None });
    let codex_auth = |who: &str| json!({ "tokens": { "access_token": "tok", "account_id": who } });
    let grok_auth = |who: &str| json!({ "https://auth.x.ai::c": { "key": "tok", "user_id": who, "email": who } });
    let agents: [(UsageSource, &dyn Fn(&str) -> Value); 2] = [(codex, &codex_auth), (grok, &grok_auth)];
    for (source, auth) in agents {
        home.write("auth.json", auth("one").to_string());
        assert_eq!(weekly(&source().await.unwrap().unwrap()), Some(20.0));
        home.write("auth.json", auth("two").to_string());
        assert_eq!(source().await.unwrap().unwrap().weekly, None);
    }
}

/// a usage endpoint that never answers is given up
#[rt::test(paused)]
async fn a_hung_usage_endpoint_is_given_up() {
    let home = temp_dir("usage-hung-");
    let unlimited = Rc::new(RefCell::new(Vec::<String>::new()));
    let seen = unlimited.clone();
    let _hung = override_fetch(fetch_fn(move |url, init| {
        let seen = seen.clone();
        async move {
            if let Some(signal) = init.signal {
                return Err(signal.wait().await);
            }
            let body = if url.contains("/wham/") { wham(20) } else { json!({ "userId": "u", "config": { "creditUsagePercent": 20 } }) };
            seen.borrow_mut().push(url);
            Response::new(body.to_string(), ResponseInit::default())
        }
    }));
    home.write("auth.json", login());
    let codex = create_codex_source(CodexSourceOptions {
        userhome: home.path().into(),
        codex_home: Some(home.path().into()),
        now: Rc::new(now),
        shared_sessions: None,
        logger: None,
    });
    assert_eq!(codex().await.unwrap().unwrap().weekly, None);
    for login in [json!({ "key": "tok" }), json!({ "key": "tok", "user_id": "u" })] {
        home.write("auth.json", json!({ "https://auth.x.ai::c": login }).to_string());
        let grok = create_grok_source(GrokSourceOptions { grok_home: home.path().into(), auth_file: None, now: Rc::new(now), logger: None });
        assert_eq!(grok().await.unwrap().unwrap().weekly, None);
    }
    assert!(unlimited.borrow().is_empty(), "asked without a limit: {:?}", unlimited.borrow());
}
