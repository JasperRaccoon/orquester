use super::*;
use serde_json::{Value, json};

fn preset(value: Value) -> SchedulePreset {
    rt::json::from_value(value).unwrap()
}
fn runs(cron: &str, timezone: &str, count: i64, from: &str) -> Vec<String> {
    next_runs(cron, timezone, count, Some(Date::parse(from)))
}

/// "derives 5-field crons"
#[test]
fn derives_5_field_crons() {
    for (value, cron) in [
        (json!({ "kind": "minutes", "every": 15 }), Some("*/15 * * * *")),
        (json!({ "kind": "minutes", "every": 1 }), Some("* * * * *")),
        (json!({ "kind": "hours", "every": 2, "atMinute": 30 }), Some("30 */2 * * *")),
        (json!({ "kind": "hours", "every": 1, "atMinute": 0 }), Some("0 * * * *")),
        (json!({ "kind": "daily", "time": "16:00" }), Some("0 16 * * *")),
        (json!({ "kind": "daily", "time": "09:05" }), Some("5 9 * * *")),
        (json!({ "kind": "weekly", "days": [5, 1, 5], "time": "16:00" }), Some("0 16 * * 1,5")),
        (json!({ "kind": "monthly", "day": 1, "time": "09:00" }), Some("0 9 1 * *")),
        (json!({ "kind": "cron" }), None),
    ] {
        assert_eq!(preset_to_cron(&preset(value)).as_deref(), cron);
    }
}

/// "accepts 5 fields, nicknames and 6 fields with a fixed second"
#[test]
fn accepts_5_fields_nicknames_and_6_fields_with_a_fixed_second() {
    assert_eq!(validate_cron("*/5 * * * *", "UTC"), None);
    assert_eq!(validate_cron("  0 16 * * 1,5 ", "Europe/Madrid"), None);
    assert_eq!(validate_cron("@daily", "UTC"), None);
    assert_eq!(validate_cron("30 0 12 * * *", "UTC"), None);
    assert_eq!(validate_cron("0 0 L * *", "UTC"), None, "croner's last-day-of-month");
}

/// "refuses the rest with a reason"
#[test]
fn refuses_the_rest_with_a_reason() {
    for (cron, zone) in [
        ("", "UTC"),
        ("* * *", "UTC"),
        ("* * * * * * *", "UTC"),
        ("*/10 * * * * *", "UTC"),
        ("0,30 * * * * *", "UTC"),
        ("61 * * * *", "UTC"),
        ("0 0 30 2 *", "UTC"),
        ("0 9 * * *", "Mars/Olympus"),
        ("0 9 * * *", ""),
    ] {
        assert!(validate_cron(cron, zone).is_some_and(|reason| !reason.is_empty()), "{cron} in {zone} must be rejected");
    }
}

/// "every 15 minutes, from a given instant, in UTC ISO"
#[test]
fn every_15_minutes_from_a_given_instant_in_utc_iso() {
    assert_eq!(
        runs("*/15 * * * *", "UTC", 3, "2026-09-28T10:07:00Z"),
        ["2026-09-28T10:15:00.000Z", "2026-09-28T10:30:00.000Z", "2026-09-28T10:45:00.000Z"]
    );
    assert_eq!(
        next_schedule_run("0 16 * * *", "UTC", Some(Date::parse("2026-09-28T17:00:00Z"))).as_deref(),
        Some("2026-09-29T16:00:00.000Z")
    );
}

/// "a daily time follows the zone's wall clock across the spring DST change"
#[test]
fn a_daily_time_follows_the_wall_clock_across_the_spring_dst_change() {
    // Europe/Madrid moves from UTC+1 to UTC+2 on 2026-03-29.
    assert_eq!(
        runs("0 16 * * *", "Europe/Madrid", 4, "2026-03-27T00:00:00Z"),
        ["2026-03-27T15:00:00.000Z", "2026-03-28T15:00:00.000Z", "2026-03-29T14:00:00.000Z", "2026-03-30T14:00:00.000Z"]
    );
}

/// "a time that does not exist on the spring-forward day still fires once that day"
#[test]
fn a_time_that_does_not_exist_on_the_spring_forward_day_still_fires_once() {
    let runs = runs("30 2 * * *", "Europe/Madrid", 4, "2026-03-27T00:00:00Z");
    assert_eq!(runs.len(), 4);
    assert_eq!(runs.iter().filter(|run| run.starts_with("2026-03-29")).count(), 1);
    assert_eq!(runs[3], "2026-03-30T00:30:00.000Z");
}

/// "a time repeated on the fall-back day fires once"
#[test]
fn a_time_repeated_on_the_fall_back_day_fires_once() {
    // Europe/Madrid returns to UTC+1 on 2026-10-25; 02:30 happens twice.
    assert_eq!(
        runs("30 2 * * *", "Europe/Madrid", 4, "2026-10-23T00:00:00Z"),
        ["2026-10-23T00:30:00.000Z", "2026-10-24T00:30:00.000Z", "2026-10-25T00:30:00.000Z", "2026-10-26T01:30:00.000Z"]
    );
}

/// "other zones"
#[test]
fn other_zones() {
    // New York on the day it leaves DST.
    assert_eq!(
        runs("0 9 * * *", "America/New_York", 2, "2026-10-31T00:00:00Z"),
        ["2026-10-31T13:00:00.000Z", "2026-11-01T14:00:00.000Z"]
    );
    assert_eq!(runs("0 9 * * 1", "Asia/Kolkata", 1, "2026-09-28T00:00:00Z"), ["2026-09-28T03:30:00.000Z"]);
}

/// "an invalid cron or zone yields nothing"
#[test]
fn an_invalid_cron_or_zone_yields_nothing() {
    assert!(next_runs("nope", "UTC", 3, None).is_empty());
    assert!(next_runs("* * * * *", "Nowhere/Land", 3, None).is_empty());
    assert!(next_runs("* * * * *", "UTC", 0, None).is_empty());
    assert_eq!(next_schedule_run("0 0 30 2 *", "UTC", None), None);
}

/// "America/New_York fall-back: a sub-daily cron fires in the repeated hour too"
#[test]
fn new_york_fall_back_a_sub_daily_cron_fires_in_the_repeated_hour_too() {
    // 2026-11-01: 01:00–02:00 EDT (05:00–06:00Z), then 01:00–02:00 EST again (06:00–07:00Z).
    assert_eq!(
        runs("*/30 * * * *", "America/New_York", 6, "2026-11-01T04:50:00Z"),
        [
            "2026-11-01T05:00:00.000Z",
            "2026-11-01T05:30:00.000Z",
            "2026-11-01T06:00:00.000Z",
            "2026-11-01T06:30:00.000Z",
            "2026-11-01T07:00:00.000Z",
            "2026-11-01T07:30:00.000Z"
        ]
    );
    assert_eq!(
        runs("0 * * * *", "America/New_York", 3, "2026-11-01T04:50:00Z"),
        ["2026-11-01T05:00:00.000Z", "2026-11-01T06:00:00.000Z", "2026-11-01T07:00:00.000Z"]
    );
    // One step at a time, as the scheduler chains it, reaches the repeated hour too.
    let mut chained = Vec::new();
    let mut at = "2026-11-01T05:15:00.000Z".to_owned();
    for _ in 0..4 {
        at = next_schedule_run("*/30 * * * *", "America/New_York", Some(Date::parse(&at))).unwrap();
        chained.push(at.clone());
    }
    assert_eq!(
        chained,
        ["2026-11-01T05:30:00.000Z", "2026-11-01T06:00:00.000Z", "2026-11-01T06:30:00.000Z", "2026-11-01T07:00:00.000Z"]
    );
}

/// "Europe/Berlin fall-back: the repeated 02:00–03:00 fires twice for an hourly cron"
#[test]
fn berlin_fall_back_the_repeated_hour_fires_twice_for_an_hourly_cron() {
    // 2026-10-25: 02:00–03:00 CEST (00:00–01:00Z), then 02:00–03:00 CET (01:00–02:00Z).
    assert_eq!(
        runs("15 * * * *", "Europe/Berlin", 4, "2026-10-24T23:30:00Z"),
        ["2026-10-25T00:15:00.000Z", "2026-10-25T01:15:00.000Z", "2026-10-25T02:15:00.000Z", "2026-10-25T03:15:00.000Z"]
    );
}

/// "spring-forward never repeats or reorders instants"
#[test]
fn spring_forward_never_repeats_or_reorders_instants() {
    for (zone, from) in [("America/New_York", "2026-03-08T06:10:00Z"), ("Europe/Berlin", "2026-03-29T00:10:00Z")] {
        let runs = runs("*/30 * * * *", zone, 8, from);
        assert_eq!(runs.len(), 8);
        assert!(runs.windows(2).all(|pair| pair[1] > pair[0]), "{zone}: {}", runs.join(", "));
    }
    assert_eq!(
        runs("*/30 * * * *", "America/New_York", 4, "2026-03-08T06:10:00Z"),
        ["2026-03-08T06:30:00.000Z", "2026-03-08T07:00:00.000Z", "2026-03-08T07:30:00.000Z", "2026-03-08T08:00:00.000Z"]
    );
}

/// "accepts exactly the divisors of 60 (minutes) and 24 (hours)"
#[test]
fn accepts_exactly_the_divisors_of_60_and_24() {
    let minutes = [1, 2, 3, 4, 5, 6, 10, 12, 15, 20, 30];
    let hours = [1, 2, 3, 4, 6, 8, 12];
    for every in 1..=59 {
        let problem = schedule_interval_problem(&preset(json!({ "kind": "minutes", "every": every })));
        assert_eq!(problem.is_none(), minutes.contains(&every), "minutes {every}");
    }
    for every in 1..=23 {
        let problem = schedule_interval_problem(&preset(json!({ "kind": "hours", "every": every, "atMinute": 0 })));
        assert_eq!(problem.is_none(), hours.contains(&every), "hours {every}");
    }
    assert_eq!(schedule_interval_problem(&preset(json!({ "kind": "daily", "time": "09:00" }))), None);
}
