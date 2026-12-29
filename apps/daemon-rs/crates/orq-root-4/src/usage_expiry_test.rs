//! Port of apps/daemon/src/usage-expiry.test.ts
use crate::usage_claude_testing::claude_usage_fixture;
use crate::usage_parse::{ClaudeCreds, parse_claude_usage};
use orq_api_5::api_pkg::UsageWindow;
use rt::date;
use serde_json::json;

const HOUR: i64 = 3_600_000;
fn start() -> i64 {
    date::parse_ms("2026-07-21T08:00:00Z").unwrap()
}
fn percent(window: &Option<UsageWindow>) -> Option<f64> {
    window.as_ref().map(|window| window.percent)
}

/// parseClaudeUsage drops a window whose reset time has already passed
#[test]
fn a_window_already_reset_is_dropped() {
    let body = json!({
        "five_hour": { "utilization": 50, "resets_at": "2026-07-21T07:59:00Z" },
        "seven_day": { "utilization": 100, "resets_at": "2026-07-21T12:00:00Z" }
    });
    let usage = parse_claude_usage(&body, &ClaudeCreds::default(), start());
    assert_eq!(usage.session, None, "already reset: not a current reading");
    assert_eq!(percent(&usage.weekly), Some(100.0));
}

/// expired-token lastGood serves only windows that have not reset yet
#[rt::test]
async fn an_expired_token_serves_only_live_windows() {
    // The weekly window resets 1h after the fetch, the session window 4h after.
    let f = claude_usage_fixture(start(), json!({
        "five_hour": { "utilization": 50, "resets_at": date::iso(start() + 4 * HOUR) },
        "seven_day": { "utilization": 100, "resets_at": date::iso(start() + HOUR) }
    }));
    let fresh = f.source.read().await.unwrap().unwrap();
    assert_eq!(f.fetches.get(), 1);
    assert_eq!(percent(&fresh.weekly), Some(100.0), "valid while the window is current");

    // 2h later the token is expired (no refetch possible) and the weekly window has reset: the served last-known reading must not
    // keep claiming 100%.
    f.clock.set(start() + 2 * HOUR);
    let served = f.source.read().await.unwrap().unwrap();
    assert_eq!(f.fetches.get(), 1, "expired token must not refetch");
    assert!(served.stale);
    assert_eq!(served.weekly, None, "window reset an hour ago: a dead reading");
    assert_eq!(percent(&served.session), Some(50.0), "still inside its window: kept");
}

/// expired-token lastGood serves a refilled 5h window as 0% instead of dropping it
#[rt::test]
async fn a_refilled_session_window_reads_zero() {
    // The session window resets 1h after the fetch; the burnt weekly one 3 days after.
    let f = claude_usage_fixture(start(), json!({
        "five_hour": { "utilization": 31, "resets_at": date::iso(start() + HOUR) },
        "seven_day": { "utilization": 100, "resets_at": date::iso(start() + 72 * HOUR) }
    }));
    assert_eq!(percent(&f.source.read().await.unwrap().unwrap().session), Some(31.0));

    // A day later the account sat idle on its burnt week and the token is expired: the 5h window refilled, so it reads 0% (no reset
    // running), not a missing bar.
    f.clock.set(start() + 24 * HOUR);
    let served = f.source.read().await.unwrap().unwrap();
    assert!(served.stale);
    assert_eq!(served.session, Some(UsageWindow { percent: 0.0, window_minutes: Some(300.0), ..Default::default() }));
    assert_eq!(percent(&served.weekly), Some(100.0));
}

/// a source that never read a 5h window still serves none
#[rt::test]
async fn a_window_never_read_is_not_made_up() {
    let f = claude_usage_fixture(start(), json!({ "seven_day": { "utilization": 40, "resets_at": date::iso(start() + 72 * HOUR) } }));
    f.source.read().await.unwrap();
    f.clock.set(start() + 24 * HOUR);
    let served = f.source.read().await.unwrap().unwrap();
    assert_eq!(served.session, None);
    assert_eq!(percent(&served.weekly), Some(40.0));
}
