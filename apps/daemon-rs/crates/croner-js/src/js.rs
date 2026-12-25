//! The JS number, string and `Date` behaviour croner leans on.
use node_tz::{Zone, days_from_civil};

pub const HOUR_MS: i64 = 3_600_000;
const MAX_TIME: i128 = 8_640_000_000_000_000;

/// `\s` of a JS regex, and what `String.prototype.trim` strips.
pub fn is_space(c: char) -> bool {
    c == '\u{feff}' || (c.is_whitespace() && c != '\u{85}')
}

/// `parseInt(text, 10)`.
pub fn parse_int(text: &str) -> f64 {
    let text = text.trim_start_matches(is_space);
    let (sign, digits) = match text.strip_prefix('-') {
        Some(rest) => (-1.0, rest),
        None => (1.0, text.strip_prefix('+').unwrap_or(text)),
    };
    let end = digits.find(|c: char| !c.is_ascii_digit()).unwrap_or(digits.len());
    digits[..end].parse::<f64>().map_or(f64::NAN, |n| sign * n)
}

/// `String(number)`.
pub fn number(n: f64) -> String {
    ryu_js::Buffer::new().format(n).to_string()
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
