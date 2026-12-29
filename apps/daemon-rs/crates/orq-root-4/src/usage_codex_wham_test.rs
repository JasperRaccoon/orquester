//! Port of apps/daemon/src/usage-codex-wham.test.ts
use crate::usage_parse::parse_codex_wham_usage;
use orq_api_5::api_pkg::AgentUsage;
use rt::date;
use rt::json::Value;
use serde_json::json;

const RESET: &str = "2026-07-07T10:00:00Z";
fn parse(body: Value) -> AgentUsage {
    parse_codex_wham_usage(&body, date::parse_ms("2026-07-07T08:00:00Z").unwrap())
}
fn seconds(iso: &str) -> i64 {
    date::parse_ms(iso).unwrap() / 1000
}

/// maps plan_type and primary/secondary windows
#[test]
fn maps_the_plan_and_both_windows() {
    let usage = parse(json!({
        "plan_type": "pro",
        "rate_limit": {
            "primary_window": { "used_percent": 12, "reset_at": seconds(RESET), "limit_window_seconds": 18000 },
            "secondary_window": { "used_percent": 44, "reset_at": seconds(RESET), "limit_window_seconds": 604800 }
        }
    }));
    assert_eq!((usage.id.as_str(), usage.available, usage.plan.as_deref()), ("codex", true, Some("Pro")));
    let (session, weekly) = (usage.session.unwrap(), usage.weekly.unwrap());
    assert_eq!((session.percent, weekly.percent), (12.0, 44.0));
    assert_eq!(session.resets_at.as_deref(), Some("2026-07-07T10:00:00.000Z"));
    assert_eq!((session.window_minutes, weekly.window_minutes), (Some(300.0), Some(10080.0)));
}

/// a window that does not state its length has no windowMinutes
#[test]
fn an_unstated_length_stays_unstated() {
    let session = parse(json!({ "rate_limit": { "primary_window": { "used_percent": 5, "reset_at": seconds(RESET) } } })).session.unwrap();
    assert_eq!((session.percent, session.window_minutes), (5.0, None));
}

/// week-only primary_window (7d limit, no secondary) → weekly slot
#[test]
fn a_week_only_primary_window_is_the_weekly_one() {
    let reset = "2026-07-08T18:00:00Z";
    let window = json!({ "used_percent": 33, "reset_at": seconds(reset), "limit_window_seconds": 604800 });
    let usage = parse(json!({ "plan_type": "pro", "rate_limit": { "primary_window": window } }));
    assert_eq!(usage.session, None);
    let weekly = usage.weekly.unwrap();
    assert_eq!((weekly.percent, weekly.resets_at.as_deref()), (33.0, Some("2026-07-08T18:00:00.000Z")));
}

/// a window whose reset no date can hold is kept, without the reset
#[test]
fn a_window_whose_reset_no_date_can_hold_is_kept_without_the_reset() {
    let session = parse(json!({ "rate_limit": { "primary_window": { "used_percent": 5, "reset_at": seconds(RESET) * 1_000_000 } } })).session.unwrap();
    assert_eq!((session.percent, session.resets_at), (5.0, None));
}

/// unparseable payload → available:false
#[test]
fn an_unparseable_payload_is_unavailable() {
    assert!(!parse(json!({ "nope": true })).available);
}
