//! Port of apps/daemon/src/usage-parse.check.ts
use crate::usage_parse::{ClaudeCreds, find_last_codex_token_count, parse_claude_usage, parse_codex_usage, parse_grok_billing};
use orq_api_5::api_pkg::{AgentUsage, UsageWindow};
use rt::date;
use rt::json::Value;
use serde_json::json;

const FUTURE: &str = "2026-07-07T10:00:00Z";
fn now() -> i64 {
    date::parse_ms("2026-07-07T08:00:00Z").unwrap()
}
fn seconds(iso: &str) -> i64 {
    date::parse_ms(iso).unwrap() / 1000
}
fn percent(window: &Option<UsageWindow>) -> Option<f64> {
    window.as_ref().map(|window| window.percent)
}
fn percents(usage: &AgentUsage) -> (Option<f64>, Option<f64>) {
    (percent(&usage.session), percent(&usage.weekly))
}
fn minutes(usage: &AgentUsage) -> (Option<f64>, Option<f64>) {
    let of = |window: &Option<UsageWindow>| window.as_ref().and_then(|window| window.window_minutes);
    (of(&usage.session), of(&usage.weekly))
}
fn max_20x() -> ClaudeCreds {
    ClaudeCreds { subscription_type: Some("max".into()), rate_limit_tier: Some("max_20x".into()) }
}

/// Claude legacy top-level shape
#[test]
fn claude_legacy_top_level_shape() {
    let body = json!({ "five_hour": { "utilization": 45, "resets_at": FUTURE }, "seven_day": { "utilization": 69, "resets_at": FUTURE } });
    let usage = parse_claude_usage(&body, &max_20x(), now());
    assert!(usage.available);
    assert_eq!(percents(&usage), (Some(45.0), Some(69.0)));
    assert_eq!(usage.plan.as_deref(), Some("Max 20x"));
    assert_eq!(minutes(&usage), (Some(300.0), Some(10080.0)));
    assert!(!usage.stale);
}

/// Claude newer limits[] shape: the same numbers
#[test]
fn claude_limits_shape() {
    let body = json!({ "limits": [
        { "kind": "session", "percent": 45, "resets_at": FUTURE },
        { "kind": "weekly_all", "percent": 69, "resets_at": FUTURE }
    ] });
    let usage = parse_claude_usage(&body, &max_20x(), now());
    assert_eq!(percents(&usage), (Some(45.0), Some(69.0)));
    assert_eq!(minutes(&usage), (Some(300.0), Some(10080.0)));
}

/// Leak bug #52326: a reset epoch bled into utilization drops the window
#[test]
fn a_leaked_reset_epoch_drops_the_window() {
    let body = json!({ "five_hour": { "utilization": 1_783_000_000 }, "seven_day": { "utilization": 69 } });
    assert_eq!(percents(&parse_claude_usage(&body, &ClaudeCreds::default(), now())), (None, Some(69.0)));
}

/// Codex object with primary(5h)/secondary(weekly)
#[test]
fn codex_primary_and_secondary() {
    let limits = json!({
        "limit_id": "codex", "plan_type": "pro",
        "primary": { "used_percent": 3, "window_minutes": 300, "resets_at": seconds(FUTURE) },
        "secondary": { "used_percent": 37, "window_minutes": 10080, "resets_at": seconds(FUTURE) }
    });
    let codex = parse_codex_usage(&limits, now()).unwrap();
    assert_eq!(percents(&codex), (Some(3.0), Some(37.0)));
    assert_eq!(codex.plan.as_deref(), Some("Pro"));
    assert_eq!(minutes(&codex), (Some(300.0), Some(10080.0)));
}

/// Week-only plan: the sole pool lives under primary with a 7d limit, and is the weekly window, not the 5h session bar. Without a
/// stated length, a reset more than 6h away cannot be a 5h window either.
#[test]
fn a_week_only_primary_is_the_weekly_window() {
    let resets_at = seconds("2026-07-08T18:00:00Z");
    let week_only =
        parse_codex_usage(&json!({ "plan_type": "pro", "primary": { "used_percent": 33, "window_minutes": 10080, "resets_at": resets_at } }), now()).unwrap();
    assert_eq!(percents(&week_only), (None, Some(33.0)));
    let by_reset = parse_codex_usage(&json!({ "primary": { "used_percent": 40, "resets_at": resets_at } }), now()).unwrap();
    assert_eq!(percents(&by_reset), (None, Some(40.0)));
    assert_eq!(minutes(&by_reset), (None, None));
}

/// Two windows without a stated length, both near their reset: the secondary is the weekly one. A length stated on one of them decides
/// instead.
#[test]
fn two_codex_windows_near_their_reset_keep_both_slots() {
    let last_hours = |primary: Value, secondary: Value| {
        let limits = json!({
            "primary": { "used_percent": 20, "window_minutes": primary, "resets_at": seconds(FUTURE) },
            "secondary": { "used_percent": 95, "window_minutes": secondary, "resets_at": seconds(FUTURE) + 3 * 3600 }
        });
        percents(&parse_codex_usage(&limits, now()).unwrap())
    };
    assert_eq!(last_hours(Value::Null, Value::Null), (Some(20.0), Some(95.0)));
    assert_eq!(last_hours(json!(300), Value::Null), (Some(20.0), Some(95.0)));
    assert_eq!(last_hours(Value::Null, json!(300)), (Some(95.0), Some(20.0)));
}

/// Codex stale window (resets_at already past) is nulled
#[test]
fn a_codex_window_already_reset_is_dropped() {
    let limits = json!({
        "primary": { "used_percent": 3, "resets_at": seconds(FUTURE) },
        "secondary": { "used_percent": 37, "resets_at": seconds("2026-07-01T00:00:00Z") }
    });
    assert_eq!(percents(&parse_codex_usage(&limits, now()).unwrap()), (Some(3.0), None));
}

/// findLastCodexTokenCount returns the LAST token_count's rate_limits
#[test]
fn the_last_token_count_is_the_one() {
    let count = |percent: i64| {
        let limits = json!({ "primary": { "used_percent": percent } });
        json!({ "type": "event_msg", "payload": { "type": "token_count", "rate_limits": limits } }).to_string()
    };
    let message = json!({ "type": "event_msg", "payload": { "type": "agent_message", "text": "hi" } }).to_string();
    let (first, last) = (count(1), count(9));
    let limits = find_last_codex_token_count(&[&first, &message, &last, ""]).unwrap().rate_limits;
    assert_eq!(limits["primary"]["used_percent"], 9);
    assert!(find_last_codex_token_count(&["", "not json"]).is_none());
}

/// Grok billing: one weekly credit-pool window; session always null
#[test]
fn grok_billing_is_one_weekly_window() {
    let start = "2026-07-01T00:00:00Z";
    let body = json!({
        "config": { "creditUsagePercent": 22.4, "currentPeriod": { "type": "USAGE_PERIOD_TYPE_WEEKLY", "start": start, "end": FUTURE } },
        "subscriptionTier": "SuperGrok Heavy"
    });
    let grok = parse_grok_billing(&body, now());
    assert_eq!((grok.id.as_str(), grok.available), ("grok", true));
    assert_eq!(percents(&grok), (None, Some(22.4)));
    assert_eq!(grok.weekly.as_ref().unwrap().resets_at.as_deref(), Some(FUTURE));
    assert_eq!(grok.plan.as_deref(), Some("SuperGrok Heavy"));
    assert_eq!(minutes(&grok).1, Some((date::parse(FUTURE) - date::parse(start)) / 60_000.0));

    // Proto3: omitted creditUsagePercent on a live period means 0%, not unavailable.
    let zero = parse_grok_billing(&json!({ "config": { "currentPeriod": { "end": FUTURE } } }), now());
    assert!(zero.available);
    assert_eq!(percents(&zero), (None, Some(0.0)));
    assert_eq!(minutes(&zero).1, None, "no period start: length unknown");

    // A period that already ended is not current usage; garbage bodies are unavailable.
    let ended = json!({ "config": { "creditUsagePercent": 80, "currentPeriod": { "end": start } } });
    for body in [ended, json!({ "nope": true }), Value::Null] {
        assert!(!parse_grok_billing(&body, now()).available, "{body}");
    }
}
