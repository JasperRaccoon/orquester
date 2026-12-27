//! Port of packages/api/src/workflows/schedule.ts
//!
//! Automated workflows: schedules (spec §4, §6.1).
//!
//! The cron is the authority; the preset only lets the editor reopen as the user built it. `croner` computes fire times in an
//! IANA time zone; nothing here arms a timer: a `Cron` without a callback schedules nothing.
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use croner_js::{Cron, CronMode, CronOptions};
use indexmap::IndexSet;
use rt::date::{self, Date};
use rt::intl::{self, DateTimeFormat, DateTimeFormatOptions};
use rt::{num, re, str16};

use super::types::SchedulePreset;

/// `time.split(":").map(Number)`: the hour and the minute.
fn split_time(time: &str) -> (String, String) {
    let mut parts = time.split(':').map(|part| num::to_string(num::number(part)));
    let hour = parts.next().unwrap_or_else(|| "0".into());
    (hour, parts.next().unwrap_or_else(|| "0".into()))
}

/// The intervals the "every N minutes" preset offers: the divisors of 60. A cron step restarts at every hour (day), so `*/45`
/// fires at :00 and :45, not every 45 minutes; only a divisor keeps the promise the preset's words make.
pub const SCHEDULE_MINUTE_STEPS: &[i64] = &[1, 2, 3, 4, 5, 6, 10, 12, 15, 20, 30];
/// The intervals the "every N hours" preset offers: the divisors of 24.
pub const SCHEDULE_HOUR_STEPS: &[i64] = &[1, 2, 3, 4, 6, 8, 12];

/// Why a preset's interval cannot be kept evenly, or `None`. Stored definitions with such a value still load (the schema accepts
/// 1–59 / 1–23); validation reports it.
pub fn schedule_interval_problem(preset: &SchedulePreset) -> Option<String> {
    fn listed(steps: &[i64]) -> String {
        steps.iter().map(i64::to_string).collect::<Vec<_>>().join(", ")
    }
    match preset {
        SchedulePreset::Minutes { every, .. } if !SCHEDULE_MINUTE_STEPS.contains(every) => Some(format!(
            "\"Every {every} minutes\" cannot run evenly (the cron restarts every hour); pick one of {}, or write a cron",
            listed(SCHEDULE_MINUTE_STEPS)
        )),
        SchedulePreset::Hours { every, .. } if !SCHEDULE_HOUR_STEPS.contains(every) => Some(format!(
            "\"Every {every} hours\" cannot run evenly (the cron restarts every day); pick one of {}, or write a cron",
            listed(SCHEDULE_HOUR_STEPS)
        )),
        _ => None,
    }
}

/// The 5-field cron a preset stands for; `None` for the `cron` preset (the cron field is typed by hand).
pub fn preset_to_cron(preset: &SchedulePreset) -> Option<String> {
    Some(match preset {
        SchedulePreset::Minutes { every: 1, .. } => "* * * * *".into(),
        SchedulePreset::Minutes { every, .. } => format!("*/{every} * * * *"),
        SchedulePreset::Hours { every: 1, at_minute, .. } => format!("{at_minute} * * * *"),
        SchedulePreset::Hours { every, at_minute, .. } => format!("{at_minute} */{every} * * *"),
        SchedulePreset::Daily { time, .. } => {
            let (hour, minute) = split_time(time);
            format!("{minute} {hour} * * *")
        }
        SchedulePreset::Weekly { days, time, .. } => {
            let (hour, minute) = split_time(time);
            format!("{minute} {hour} * * {}", joined(&sorted_days(days)))
        }
        SchedulePreset::Monthly { day, time, .. } => {
            let (hour, minute) = split_time(time);
            format!("{minute} {hour} {day} * *")
        }
        SchedulePreset::Cron { .. } | SchedulePreset::Other(_) => return None,
    })
}

const DAY_NAMES: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];

/// The days once each, in order.
fn sorted_days(days: &[i64]) -> Vec<i64> {
    let mut days = days.to_vec();
    days.sort_unstable();
    days.dedup();
    days
}
fn joined(days: &[i64]) -> String {
    days.iter().map(i64::to_string).collect::<Vec<_>>().join(",")
}

fn normalise_cron(cron: &str) -> String {
    re!(r"\s+").split(str16::trim(cron)).join(" ")
}

/// Short text for a schedule: "Every 15 min", "Every 2 h at :30", "Daily at 16:00", "Mon, Fri at 16:00", "Monthly on day 1 at
/// 09:00", or "Cron 0 16 * * 1,5" when the preset is `cron` or no longer matches the cron (the cron is the authority).
pub fn describe_schedule(preset: &SchedulePreset, cron: &str) -> String {
    let derived = preset_to_cron(preset);
    if derived.is_none_or(|derived| normalise_cron(&derived) != normalise_cron(cron)) {
        return format!("Cron {}", normalise_cron(cron));
    }
    match preset {
        SchedulePreset::Minutes { every: 1, .. } => "Every minute".into(),
        SchedulePreset::Minutes { every, .. } => format!("Every {every} min"),
        SchedulePreset::Hours { every, at_minute, .. } => {
            let at = if *at_minute == 0 { String::new() } else { format!(" at :{}", str16::pad_start(&at_minute.to_string(), 2, "0")) };
            if *every == 1 { format!("Every hour{at}") } else { format!("Every {every} h{at}") }
        }
        SchedulePreset::Daily { time, .. } => format!("Daily at {time}"),
        SchedulePreset::Weekly { days, time, .. } => {
            let days = sorted_days(days);
            if days.len() == 7 {
                return format!("Daily at {time}");
            }
            match joined(&days).as_str() {
                "1,2,3,4,5" => return format!("Weekdays at {time}"),
                "0,6" => return format!("Weekends at {time}"),
                _ => {}
            }
            // Monday first, Sunday last.
            let ordered = days.iter().filter(|&&day| day != 0).chain(days.iter().filter(|&&day| day == 0));
            let names: Vec<_> = ordered.map(|&day| usize::try_from(day).ok().and_then(|day| DAY_NAMES.get(day)).copied().unwrap_or("")).collect();
            format!("{} at {time}", names.join(", "))
        }
        SchedulePreset::Monthly { day, time, .. } => format!("Monthly on day {day} at {time}"),
        SchedulePreset::Cron { .. } | SchedulePreset::Other(_) => format!("Cron {}", normalise_cron(cron)),
    }
}

/// True when `time_zone` is an IANA zone this runtime knows.
pub fn is_valid_time_zone(time_zone: &str) -> bool {
    !str16::trim(time_zone).is_empty() && intl::is_valid_time_zone(time_zone)
}

fn make_cron(cron: &str, timezone: &str) -> rt::Result<Rc<Cron>> {
    Cron::new(
        normalise_cron(cron),
        CronOptions { timezone: Some(timezone.into()), mode: CronMode::FiveOrSixParts, paused: true, ..Default::default() },
    )
}

/// Why a cron (in a time zone) cannot schedule a workflow, or `None` when it can: 5 fields, or 6 with a single fixed second (the
/// minimum interval is one minute), a known time zone, and at least one future fire time.
pub fn validate_cron(cron: &str, timezone: &str) -> Option<String> {
    let trimmed = str16::trim(cron);
    if trimmed.is_empty() {
        return Some("The schedule has no cron expression".into());
    }
    if !is_valid_time_zone(timezone) {
        return Some(format!("Unknown time zone \"{timezone}\""));
    }
    if !trimmed.starts_with('@') {
        let normalised = normalise_cron(cron);
        let fields: Vec<_> = normalised.split(' ').collect();
        if fields.len() != 5 && fields.len() != 6 {
            return Some(format!(
                "A cron has 5 fields (minute hour day month weekday), or 6 with seconds first — this one has {}",
                fields.len()
            ));
        }
        if fields.len() == 6 && !re!(r"^([0-9]|[1-5][0-9])$").test(fields[0]) {
            return Some("With 6 fields the seconds must be one fixed value (0–59): a workflow runs at most once a minute".into());
        }
    }
    let job = match make_cron(cron, timezone) {
        Ok(job) => job,
        Err(error) => return Some(format!("Invalid cron: {}", error.message())),
    };
    let problem = match job.next_run(None) {
        Ok(Some(_)) => None,
        Ok(None) => Some("This cron never fires".into()),
        Err(error) => Some(format!("Invalid cron: {}", error.message())),
    };
    job.stop();
    problem
}

/// How far back twins of the repeated fall-back hour are looked for (DST shifts are ≤ 2 h).
const DST_LOOKBACK_MS: i64 = 2 * 60 * 60_000 + 60_000;
/// Bound on croner steps per call (a sparse cron needs `count`, an every-minute one `count + 121`).
const MAX_CRON_STEPS: usize = 1_000;

/// True for a cron that fires more than once a day by its hour field (`*`, a step like `*/2`, or `@hourly`): such a schedule
/// means "every so often" in REAL time, so the hour a DST fall-back repeats must fire again. A daily-style cron (`30 1 * * *`)
/// keeps firing once, croner's choice.
fn is_sub_daily_cron(cron: &str) -> bool {
    let normalised = normalise_cron(cron);
    if normalised.starts_with('@') {
        return re!(r"^@hourly$", "i").test(&normalised);
    }
    let fields: Vec<_> = normalised.split(' ').collect();
    let hour = fields.get(if fields.len() == 6 { 2 } else { 1 });
    hour.is_some_and(|hour| *hour == "*" || hour.contains('/'))
}

thread_local! {
    static LOCAL_FORMATTERS: RefCell<HashMap<String, DateTimeFormat>> = RefCell::default();
}

/// `time_zone`'s wall-clock minute at `ms`, as a UTC epoch (so two instants compare by local time).
fn local_wall_ms(ms: i64, time_zone: &str) -> rt::Result<i64> {
    LOCAL_FORMATTERS.with_borrow_mut(|formatters| {
        if !formatters.contains_key(time_zone) {
            let format = DateTimeFormat::new(DateTimeFormatOptions {
                time_zone: Some(time_zone.into()),
                hour_cycle: "h23",
                year: "numeric",
                month: "numeric",
                day: "numeric",
                hour: "numeric",
                minute: "numeric",
                ..Default::default()
            })?;
            formatters.insert(time_zone.to_owned(), format);
        }
        let parts = formatters[time_zone].format_to_parts(ms as f64)?;
        let part = |kind| num::number(intl::part(&parts, kind)) as i64;
        Ok(date::utc(part("year"), part("month") - 1, part("day"), part("hour"), part("minute"), 0, 0))
    })
}

/// The second occurrence of `ms`'s wall-clock time when a DST fall-back repeats it: the zone's offset shrinks by `shift` within
/// the next few hours and `ms + shift` reads the same local minute.
fn fall_back_twin(ms: i64, time_zone: &str) -> rt::Result<Option<i64>> {
    let offset_at = |at: i64| Ok::<_, rt::Error>(local_wall_ms(at, time_zone)? - at.div_euclid(60_000) * 60_000);
    let shift = offset_at(ms)? - offset_at(ms + DST_LOOKBACK_MS)?;
    if shift <= 0 {
        return Ok(None);
    }
    let twin = ms + shift;
    Ok((local_wall_ms(twin, time_zone)? == local_wall_ms(ms, time_zone)?).then_some(twin))
}

/// `next_runs`' steps, with the job made; an error answers no run.
fn collect_runs(job: &Cron, cron: &str, timezone: &str, wanted: usize, start: Date) -> rt::Result<Vec<String>> {
    let Some(from_ms) = start.ms() else { return Ok(Vec::new()) };
    let sub_daily = is_sub_daily_cron(cron);
    // A twin can fall after `from` while its first occurrence lies before it: look back for those.
    let mut cursor = if sub_daily { from_ms - DST_LOOKBACK_MS } else { from_ms };
    let mut candidates = IndexSet::new();
    let mut after = 0;
    let mut step = 0;
    while step < MAX_CRON_STEPS && after < wanted {
        step += 1;
        let Some(next) = job.next_run(cursor)? else { break };
        if next <= cursor {
            cursor += 60_000; // never step backwards
            continue;
        }
        cursor = next;
        candidates.insert(next);
        if next > from_ms {
            after += 1;
        }
        if sub_daily {
            candidates.extend(fall_back_twin(next, timezone)?);
        }
    }
    // Every twin is later than its own run, so the `wanted` earliest are all among these.
    let mut runs: Vec<_> = candidates.into_iter().filter(|&ms| ms > from_ms).collect();
    runs.sort_unstable();
    runs.into_iter().take(wanted).map(|ms| Date::from_ms(ms).to_iso_string()).collect()
}

/// The next `count` (at most 100) fire times after `from` (default now; TS's string form is `Date::parse(text)`), as ISO strings
/// in UTC, strictly increasing. Empty for an invalid cron or an invalid date. Steps croner one run at a time (its `nextRuns`
/// chains in local time and repeats instants across a spring-forward gap), and for a sub-daily cron adds the second occurrence
/// of every run in an hour a fall-back repeats (croner skips it).
pub fn next_runs(cron: &str, timezone: &str, count: i64, from: Option<Date>) -> Vec<String> {
    if validate_cron(cron, timezone).is_some() || count <= 0 {
        return Vec::new();
    }
    let Ok(job) = make_cron(cron, timezone) else { return Vec::new() };
    let runs = collect_runs(&job, cron, timezone, count.min(100) as usize, from.unwrap_or_else(Date::now));
    job.stop();
    runs.unwrap_or_default()
}

/// The next fire time after `from` (default now), or `None`.
pub fn next_schedule_run(cron: &str, timezone: &str, from: Option<Date>) -> Option<String> {
    next_runs(cron, timezone, 1, from).into_iter().next()
}

#[cfg(test)]
#[path = "schedule_test.rs"]
mod schedule_test;
