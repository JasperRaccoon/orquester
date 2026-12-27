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

/// `String(date)`: local time. ICU's name of the zone for the common ones, the C library's abbreviation otherwise.
pub fn to_js_string(ms: f64) -> String {
    let date = Date::new(ms);
    let (Some(ms), Some(f)) = (date.ms(), date.local_fields()) else { return "Invalid Date".into() };
    let wd = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"][f.weekday.rem_euclid(7) as usize];
    let mo = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"][f.month.rem_euclid(12) as usize];
    let year = if f.year < 0 { format!("-{:06}", -f.year) } else { format!("{:04}", f.year) };
    let offset = -date.get_timezone_offset();
    let (sign, o) = if offset < 0 { ('-', -offset) } else { ('+', offset) };
    let zone = zone_name(ms.div_euclid(1000), offset);
    format!("{wd} {mo} {:02} {year} {:02}:{:02}:{:02} GMT{sign}{:02}{:02} ({zone})", f.day, f.hours, f.minutes, f.seconds, o / 60, o % 60)
}

fn zone_name(secs: i64, offset: i64) -> String {
    let abbreviation = abbreviation(secs);
    match (abbreviation.as_str(), offset) {
        ("UTC" | "", _) => "Coordinated Universal Time",
        ("GMT", 0) => "Greenwich Mean Time",
        ("BST", 60) => "British Summer Time",
        ("IST", 60) => "Irish Standard Time",
        ("IST", 330) => "India Standard Time",
        ("WET", _) => "Western European Standard Time",
        ("WEST", _) => "Western European Summer Time",
        ("CET", _) => "Central European Standard Time",
        ("CEST", _) => "Central European Summer Time",
        ("EET", _) => "Eastern European Standard Time",
        ("EEST", _) => "Eastern European Summer Time",
        ("MSK", _) => "Moscow Standard Time",
        ("EST", -300) => "Eastern Standard Time",
        ("EDT", -240) => "Eastern Daylight Time",
        ("CST", -360) => "Central Standard Time",
        ("CDT", -300) => "Central Daylight Time",
        ("MST", -420) => "Mountain Standard Time",
        ("MDT", -360) => "Mountain Daylight Time",
        ("PST", -480) => "Pacific Standard Time",
        ("PDT", -420) => "Pacific Daylight Time",
        ("CST", 480) => "China Standard Time",
        ("JST", _) => "Japan Standard Time",
        ("KST", _) => "Korean Standard Time",
        ("AEST", _) => "Australian Eastern Standard Time",
        ("AEDT", _) => "Australian Eastern Daylight Time",
        _ => return abbreviation,
    }
    .into()
}
fn abbreviation(secs: i64) -> String {
    // SAFETY: `localtime_r` fills `tm`; `tm_zone` is a NUL-terminated string the C library keeps alive.
    unsafe {
        let mut tm: libc::tm = std::mem::zeroed();
        let t = secs as libc::time_t;
        if libc::localtime_r(&t, &mut tm).is_null() || tm.tm_zone.is_null() {
            return String::new();
        }
        std::ffi::CStr::from_ptr(tm.tm_zone).to_string_lossy().into_owned()
    }
}
