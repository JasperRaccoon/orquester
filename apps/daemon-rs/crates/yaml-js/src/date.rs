//! The parts of `Date` the package reaches, over `rt_js::date`.
use rt_js::date::Date;

/// `Date.UTC(year, month, day, h, mi, s, ms)`, `month` zero-based.
pub fn utc(year: i64, month: i64, day: i64, h: i64, mi: i64, s: i64, ms: i64) -> f64 {
    rt_js::date::utc(year, month, day, h, mi, s, ms) as f64
}
/// `new Date(ms).getTime()`.
pub fn time_clip(ms: f64) -> f64 {
    Date::new(ms).get_time()
}
/// `date.toISOString()`; `None` for an invalid date.
pub fn to_iso_string(ms: f64) -> Option<String> {
    Date::new(ms).to_json()
}
