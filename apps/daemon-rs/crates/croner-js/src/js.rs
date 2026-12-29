//! The JS number, string and `Date` behaviour croner leans on.
use node_tz::{Zone, days_from_civil};
pub use rt_js::num::to_string as number;
pub use rt_js::str16::is_whitespace as is_space;

pub const HOUR_MS: i64 = 3_600_000;
const MAX_TIME: i128 = 8_640_000_000_000_000;

/// `parseInt(text, 10)`.
pub fn parse_int(text: &str) -> f64 {
    rt_js::num::parse_int(text, 10)
}

/// `Date.UTC(year, month0, …)` with fields out of their ranges carried over, years 0-99 meaning 19xx, and `None`
/// for a time no `Date` can hold (NaN).
pub fn date_utc(year: i64, month0: i64, day: i64, hour: i64, minute: i64, second: i64, ms: i64) -> Option<i64> {
    let year = if (0..=99).contains(&year) { 1900 + year } else { year };
    if year.abs() > 400_000 || month0.abs() > 4_000_000 {
        return None;
    }
    let days = days_from_civil(year + month0.div_euclid(12), month0.rem_euclid(12) + 1, 1);
    let time = (i128::from(days) + i128::from(day) - 1) * 86_400_000
        + i128::from(hour) * 3_600_000
        + i128::from(minute) * 60_000
        + i128::from(second) * 1000
        + i128::from(ms);
    (time.abs() <= MAX_TIME).then_some(time as i64)
}

/// `new Date(year, month0, …)`: `date_utc` read in the process's zone.
pub fn date_local(year: i64, month0: i64, day: i64, hour: i64, minute: i64, second: i64, ms: i64) -> Option<i64> {
    date_utc(year, month0, day, hour, minute, second, ms).map(|local| Zone::system().from_local_ms(local))
}

/// `Date.UTC(year, month0, day)` for a real calendar date, and its `getUTCDay()`.
pub fn weekday(year: i64, month0: i64, day: i64) -> i64 {
    date_utc(year, month0, day, 0, 0, 0, 0).map_or(0, |t| i64::from(node_tz::fields_of(t).weekday))
}
