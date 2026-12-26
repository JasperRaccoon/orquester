//! Port of packages/api/src/workflows/schedule.ts
//!
//! Automated workflows: schedules (spec §4, §6.1).
//!
//! The cron is the authority; the preset only lets the editor reopen as the user built it. `croner` computes fire times in an
//! IANA time zone; nothing here arms a timer: a `Cron` without a callback schedules nothing.
use rt::date::Date;

use super::types::SchedulePreset;

/// The intervals the "every N minutes" preset offers: the divisors of 60. A cron step restarts at every hour (day), so `*/45`
/// fires at :00 and :45, not every 45 minutes; only a divisor keeps the promise the preset's words make.
pub const SCHEDULE_MINUTE_STEPS: &[i64] = &[1, 2, 3, 4, 5, 6, 10, 12, 15, 20, 30];
/// The intervals the "every N hours" preset offers: the divisors of 24.
pub const SCHEDULE_HOUR_STEPS: &[i64] = &[1, 2, 3, 4, 6, 8, 12];

/// Why a preset's interval cannot be kept evenly, or `None`. Stored definitions with such a value still load (the schema accepts
/// 1–59 / 1–23); validation reports it.
pub fn schedule_interval_problem(preset: &SchedulePreset) -> Option<String> {
    todo!()
}

/// The 5-field cron a preset stands for; `None` for the `cron` preset (the cron field is typed by hand).
pub fn preset_to_cron(preset: &SchedulePreset) -> Option<String> {
    todo!()
}

/// Short text for a schedule: "Every 15 min", "Every 2 h at :30", "Daily at 16:00", "Mon, Fri at 16:00", "Monthly on day 1 at
/// 09:00", or "Cron 0 16 * * 1,5" when the preset is `cron` or no longer matches the cron (the cron is the authority).
pub fn describe_schedule(preset: &SchedulePreset, cron: &str) -> String {
    todo!()
}

/// True when `time_zone` is an IANA zone this runtime knows.
pub fn is_valid_time_zone(time_zone: &str) -> bool {
    todo!()
}

/// Why a cron (in a time zone) cannot schedule a workflow, or `None` when it can: 5 fields, or 6 with a single fixed second (the
/// minimum interval is one minute), a known time zone, and at least one future fire time.
pub fn validate_cron(cron: &str, timezone: &str) -> Option<String> {
    todo!()
}

/// The next `count` (at most 100) fire times after `from` (default now; TS's string form is `Date::parse(text)`), as ISO strings
/// in UTC, strictly increasing. Empty for an invalid cron or an invalid date. Steps croner one run at a time (its `nextRuns`
/// chains in local time and repeats instants across a spring-forward gap), and for a sub-daily cron adds the second occurrence
/// of every run in an hour a fall-back repeats (croner skips it).
pub fn next_runs(cron: &str, timezone: &str, count: i64, from: Option<Date>) -> Vec<String> {
    todo!()
}

/// The next fire time after `from` (default now), or `None`.
pub fn next_schedule_run(cron: &str, timezone: &str, from: Option<Date>) -> Option<String> {
    todo!()
}
