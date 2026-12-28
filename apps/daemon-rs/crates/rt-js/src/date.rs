//! `Date`. A `Date` is its millisecond value, `NaN` when invalid. The local zone is `TZ`, else the host's.
//! Shortcuts for what the daemon does most: `iso(ms)` = `new Date(ms).toISOString()`, `now_iso()`, `parse(s)`.
/// A time zone; `Zone::find(name)` finds one, `offset_seconds(ms)` is how far ahead of UTC it is.
pub use node_tz::Zone;
use rt_core::{Error, Result, time};
use std::fmt;

const DAY: f64 = 86_400_000.0;
const DAYS: [&str; 7] = ["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"];
const MONTHS: [&str; 12] =
    ["January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December"];

/// The local zone (`.name()` is its IANA name). Follows changes to `TZ`.
pub fn local_zone() -> Zone {
    Zone::system()
}
/// The instant at which clocks in `zone` show `wall` (local time as if UTC); `NaN` outside `Date`'s range.
fn to_utc(zone: &Zone, wall: f64) -> f64 {
    if wall.abs() <= 8.64e15 + DAY { zone.from_local_ms(wall as i64) as f64 } else { f64::NAN }
}

fn days_from_civil(year: f64, month: f64) -> f64 {
    // Day number of the first of `month` (0-based, any size) of `year`.
    let y = year + (month / 12.0).floor();
    let m = month.rem_euclid(12.0);
    let y = if m < 2.0 { y - 1.0 } else { y };
    let era = (y / 400.0).floor();
    let yoe = y - era * 400.0;
    let doy = ((153.0 * ((m + 10.0) % 12.0) + 2.0) / 5.0).floor();
    era * 146_097.0 + yoe * 365.0 + (yoe / 4.0).floor() - (yoe / 100.0).floor() + doy - 719_468.0
}
fn clip(ms: f64) -> f64 {
    if ms.is_finite() && ms.abs() <= 8.64e15 { ms.trunc() + 0.0 } else { f64::NAN }
}
fn make(year: f64, month: f64, day: f64, hours: f64, minutes: f64, seconds: f64, ms: f64) -> f64 {
    let all = [year, month, day, hours, minutes, seconds, ms];
    if all.iter().any(|n| !n.is_finite()) {
        return f64::NAN;
    }
    let [year, month, day, hours, minutes, seconds, ms] = all.map(f64::trunc);
    (days_from_civil(year, month) + day - 1.0) * DAY + hours * 3_600_000.0 + minutes * 60_000.0 + seconds * 1000.0 + ms
}
fn full_year(year: f64) -> f64 {
    if (0.0..=99.0).contains(&year.trunc()) { 1900.0 + year.trunc() } else { year }
}
/// `Date.UTC(year, month, day, hours, minutes, seconds, ms)`; `month` from 0, years 0 to 99 are 19xx, overflow carries.
/// Pass 1 for a day TS leaves out, 0 for the rest.
pub fn utc(year: i64, month: i64, day: i64, hours: i64, minutes: i64, seconds: i64, ms: i64) -> i64 {
    clip(make(full_year(year as f64), month as f64, day as f64, hours as f64, minutes as f64, seconds as f64, ms as f64)) as i64
}
/// `Date.UTC` of numbers that may be `NaN` or fractional.
pub fn utc_f64(year: f64, month: f64, day: f64, hours: f64, minutes: f64, seconds: f64, ms: f64) -> f64 {
    clip(make(full_year(year), month, day, hours, minutes, seconds, ms))
}
/// `Date.now()`; follows the mocked clock in tests.
pub fn now() -> i64 {
    time::now_ms()
}
/// `new Date().toISOString()`.
pub fn now_iso() -> String {
    iso(now())
}
/// `new Date(ms).toISOString()` for a timestamp known to be valid. One out of range (where JS throws) gives `""`;
/// use `Date::to_iso_string` when it can be.
pub fn iso(ms: i64) -> String {
    Date::new(ms as f64).to_iso_string().unwrap_or_default()
}
/// `Date.parse(s)`, `NaN` when it is not a date. V8's own lenient parser: ISO, RFC 2822, `"Jan 5 2026 10:00 PST"`, …
pub fn parse(s: &str) -> f64 {
    parse_iso(s.as_bytes()).unwrap_or_else(|| Parser::new(s).run().unwrap_or(f64::NAN))
}
/// `Date.parse(s)` with `NaN` as `None`: `const t = Date.parse(s); if (Number.isFinite(t))`.
pub fn parse_ms(s: &str) -> Option<i64> {
    let ms = parse(s);
    ms.is_finite().then_some(ms as i64)
}

/// A JS `Date` (immutable: setters return the changed one). `PartialEq` is false for two invalid dates, as `getTime()` comparison is.
#[derive(Clone, Copy, PartialEq, PartialOrd)]
pub struct Date(f64);
/// The calendar fields of an instant.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Fields {
    pub year: i64,
    /// From 0.
    pub month: i64,
    pub day: i64,
    /// Sunday is 0.
    pub weekday: i64,
    pub hours: i64,
    pub minutes: i64,
    pub seconds: i64,
    pub ms: i64,
}
/// The UTC fields of `ms`, a valid time.
pub fn fields(ms: f64) -> Fields {
    let days = (ms / DAY).floor() as i64;
    let rest = ms.rem_euclid(DAY) as i64;
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let month = if mp < 10 { mp + 2 } else { mp - 10 };
    Fields {
        year: yoe + era * 400 + (month < 2) as i64,
        month,
        day: doy - (153 * mp + 2) / 5 + 1,
        weekday: (days + 4).rem_euclid(7),
        hours: rest / 3_600_000,
        minutes: rest / 60_000 % 60,
        seconds: rest / 1000 % 60,
        ms: rest % 1000,
    }
}

macro_rules! getters {
    ($($local:ident $utc:ident $field:ident $js:literal;)*) => {$(
        #[doc = concat!("`date.get", $js, "()` in the local zone; -1 for an invalid date (JS: `NaN`).")]
        pub fn $local(&self) -> i64 { self.local_fields().map_or(-1, |f| f.$field) }
        #[doc = concat!("`date.getUTC", $js, "()`; -1 for an invalid date (JS: `NaN`).")]
        pub fn $utc(&self) -> i64 { self.utc_fields().map_or(-1, |f| f.$field) }
    )*};
}
impl Date {
    /// `new Date(ms)`; out of range or `NaN` is an invalid date.
    pub fn new(ms: f64) -> Date {
        Date(clip(ms))
    }
    /// `new Date(ms)` of an integer.
    pub fn from_ms(ms: i64) -> Date {
        Date::new(ms as f64)
    }
    /// `new Date()`.
    pub fn now() -> Date {
        Date::from_ms(now())
    }
    /// `new Date(string)`.
    pub fn parse(s: &str) -> Date {
        Date(parse(s))
    }
    /// `new Date(year, month, day, hours, minutes, seconds, ms)` in the local zone; `month` from 0.
    pub fn local(year: i64, month: i64, day: i64, hours: i64, minutes: i64, seconds: i64, ms: i64) -> Date {
        let wall = make(full_year(year as f64), month as f64, day as f64, hours as f64, minutes as f64, seconds as f64, ms as f64);
        Date::new(to_utc(&local_zone(), wall))
    }
    /// `date.getTime()` / `Number(date)`; `NaN` when invalid.
    pub fn get_time(&self) -> f64 {
        self.0
    }
    /// `date.getTime()` as an integer, `None` when invalid.
    pub fn ms(&self) -> Option<i64> {
        self.is_valid().then_some(self.0 as i64)
    }
    /// `!Number.isNaN(date.getTime())`.
    pub fn is_valid(&self) -> bool {
        !self.0.is_nan()
    }
    /// `date.toISOString()`; `RangeError: Invalid time value` when invalid.
    pub fn to_iso_string(&self) -> Result<String> {
        let f = self.utc_fields().ok_or_else(|| Error::range_error("Invalid time value"))?;
        let year = match f.year {
            0..=9999 => format!("{:04}", f.year),
            y => format!("{}{:06}", if y < 0 { '-' } else { '+' }, y.abs()),
        };
        Ok(format!("{year}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z", f.month + 1, f.day, f.hours, f.minutes, f.seconds, f.ms))
    }
    /// `date.toJSON()`: `None` is `null`.
    pub fn to_json(&self) -> Option<String> {
        self.to_iso_string().ok()
    }
    /// `date.toUTCString()`: `Tue, 15 Nov 1994 08:12:31 GMT`, or `Invalid Date`.
    pub fn to_utc_string(&self) -> String {
        match self.utc_fields() {
            None => "Invalid Date".into(),
            Some(f) => format!(
                "{}, {:02} {} {} {:02}:{:02}:{:02} GMT",
                &DAYS[f.weekday as usize][..3], f.day, &MONTHS[f.month as usize][..3], signed_year(f.year), f.hours, f.minutes, f.seconds
            ),
        }
    }
    /// `String(date)`: `Tue Nov 15 1994 09:12:31 GMT+0100 (Central European Standard Time)`, or `Invalid Date`.
    pub fn to_js_string(&self) -> String {
        let (Some(ms), Some(f)) = (self.ms(), self.local_fields()) else { return "Invalid Date".into() };
        let offset = -self.get_timezone_offset();
        let (sign, o) = (if offset < 0 { '-' } else { '+' }, offset.abs());
        format!(
            "{} {} {:02} {} {:02}:{:02}:{:02} GMT{sign}{:02}{:02} ({})",
            &DAYS[f.weekday as usize][..3], &MONTHS[f.month as usize][..3], f.day, signed_year(f.year), f.hours, f.minutes, f.seconds, o / 60, o % 60,
            zone_name(ms.div_euclid(1000), offset)
        )
    }
    /// The UTC fields, `None` when invalid.
    pub fn utc_fields(&self) -> Option<Fields> {
        self.is_valid().then(|| fields(self.0))
    }
    /// The local zone's fields, `None` when invalid.
    pub fn local_fields(&self) -> Option<Fields> {
        self.fields_in(&local_zone())
    }
    /// The fields clocks in `zone` show.
    pub fn fields_in(&self, zone: &Zone) -> Option<Fields> {
        self.is_valid().then(|| fields(self.0 + f64::from(zone.offset_seconds(self.0 as i64)) * 1000.0))
    }
    getters! {
        get_full_year get_utc_full_year year "FullYear"; get_month get_utc_month month "Month"; get_date get_utc_date day "Date";
        get_day get_utc_day weekday "Day"; get_hours get_utc_hours hours "Hours"; get_minutes get_utc_minutes minutes "Minutes";
        get_seconds get_utc_seconds seconds "Seconds"; get_milliseconds get_utc_milliseconds ms "Milliseconds";
    }
    /// `date.getTimezoneOffset()`: minutes, positive west of UTC (0 for an invalid date).
    pub fn get_timezone_offset(&self) -> i64 {
        if self.is_valid() { i64::from(-local_zone().offset_seconds(self.0 as i64) / 60) } else { 0 }
    }
    fn edit(&self, zone: &Zone, f: impl FnOnce(&mut Fields)) -> Date {
        let Some(mut x) = self.fields_in(zone) else { return *self };
        f(&mut x);
        let wall = make(x.year as f64, x.month as f64, x.day as f64, x.hours as f64, x.minutes as f64, x.seconds as f64, x.ms as f64);
        Date::new(to_utc(zone, wall))
    }
    /// `date.setHours(hours, minutes, seconds, ms)` in the local zone.
    pub fn set_hours(&self, hours: i64, minutes: i64, seconds: i64, ms: i64) -> Date {
        self.edit(&local_zone(), |f| (f.hours, f.minutes, f.seconds, f.ms) = (hours, minutes, seconds, ms))
    }
    /// `date.setDate(day)` in the local zone; overflow moves the month.
    pub fn set_date(&self, day: i64) -> Date {
        self.edit(&local_zone(), |f| f.day = day)
    }
    /// `date.setUTCHours(hours, minutes, seconds, ms)`.
    pub fn set_utc_hours(&self, hours: i64, minutes: i64, seconds: i64, ms: i64) -> Date {
        self.edit(&Zone::utc(), |f| (f.hours, f.minutes, f.seconds, f.ms) = (hours, minutes, seconds, ms))
    }
    /// `date.setUTCDate(day)`.
    pub fn set_utc_date(&self, day: i64) -> Date {
        self.edit(&Zone::utc(), |f| f.day = day)
    }
}
fn signed_year(y: i64) -> String {
    if y < 0 { format!("-{:06}", -y) } else { format!("{y:04}") }
}
/// ICU's name of the local zone for the common ones, the C library's abbreviation otherwise.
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
/// The ISO text, or `Invalid Date`.
impl fmt::Debug for Date {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.to_iso_string().as_deref().unwrap_or("Invalid Date"))
    }
}
/// A `Date` in a persisted object: its ISO string, `null` when invalid.
impl serde::Serialize for Date {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        self.to_json().serialize(s)
    }
}

/// The two forms almost every date has: `2026-01-02T03:04:05.678Z` and the same without milliseconds.
fn parse_iso(b: &[u8]) -> Option<f64> {
    let shape: &[u8] = match b.len() {
        24 => b"0000-00-00T00:00:00.000Z",
        20 => b"0000-00-00T00:00:00Z",
        _ => return None,
    };
    if !b.iter().zip(shape).all(|(c, s)| if *s == b'0' { c.is_ascii_digit() } else { c == s }) {
        return None;
    }
    let n = |from: usize, len: usize| b[from..from + len].iter().fold(0, |n, c| n * 10 + (c - b'0') as i64);
    let (mo, d, h, mi, s) = (n(5, 2), n(8, 2), n(11, 2), n(14, 2), n(17, 2));
    if !(1..=12).contains(&mo) || !(1..=31).contains(&d) || h > 23 || mi > 59 || s > 59 {
        return None;
    }
    let ms = if b.len() == 24 { n(20, 3) } else { 0 };
    Some(make(n(0, 4) as f64, (mo - 1) as f64, d as f64, h as f64, mi as f64, s as f64, ms as f64))
}

// ---------------------------------------------------------------- V8's dateparser

#[derive(Clone, Copy, Debug, PartialEq)]
enum Word {
    Month(i64),
    AmPm(i64),
    Zone(i64),
    T,
    Other,
}
#[derive(Clone, Copy, Debug, PartialEq)]
enum Token {
    End,
    Invalid,
    Number(i64, usize),
    Symbol(char),
    Word(Word, usize),
    White,
    Unknown,
}
impl Token {
    fn sign(self) -> Option<i64> {
        match self {
            Token::Symbol('+') => Some(1),
            Token::Symbol('-') => Some(-1),
            _ => None,
        }
    }
    fn fixed(self, digits: usize, max: i64) -> Option<i64> {
        match self {
            Token::Number(n, l) if l == digits && n <= max => Some(n),
            _ => None,
        }
    }
    fn is_z(self) -> bool {
        self == Token::Word(Word::Zone(0), 1)
    }
}
struct Parser {
    c: Vec<char>,
    at: usize,
    next: Token,
    day: Vec<i64>,
    month: Option<i64>,
    iso: bool,
    time: Vec<i64>,
    hour_offset: Option<i64>,
    sign: Option<i64>,
    tz_hour: Option<i64>,
    tz_minute: Option<i64>,
}
impl Parser {
    fn new(s: &str) -> Self {
        let mut p = Parser {
            c: s.chars().collect(),
            at: 0,
            next: Token::End,
            day: Vec::new(),
            month: None,
            iso: false,
            time: Vec::new(),
            hour_offset: None,
            sign: None,
            tz_hour: None,
            tz_minute: None,
        };
        p.next = p.scan();
        p
    }
    fn scan(&mut self) -> Token {
        let white = crate::str16::is_whitespace;
        let Some(&c) = self.c.get(self.at) else { return Token::End };
        let start = self.at;
        if c.is_ascii_digit() {
            let run = self.c[start..].iter().take_while(|c| c.is_ascii_digit()).count();
            self.at += run;
            let value = self.c[start..self.at].iter().skip_while(|c| **c == '0').take(9).fold(0, |n, c| n * 10 + (*c as i64 - 48));
            return Token::Number(value, run);
        }
        self.at += 1;
        if matches!(c, ':' | '-' | '+' | '.' | ')') {
            return Token::Symbol(c);
        }
        if c >= 'A' && !white(c) {
            while self.c.get(self.at).is_some_and(|c| *c >= 'A' && !white(*c)) {
                self.at += 1;
            }
            let len = self.at - start;
            let head: String = self.c[start..self.at].iter().take(3).map(char::to_ascii_lowercase).collect();
            if let Some(m) = MONTHS.iter().position(|m| m[..3].eq_ignore_ascii_case(&head)) {
                return Token::Word(Word::Month(m as i64 + 1), len);
            }
            let word = match head.as_str() {
                _ if len > 3 => Word::Other,
                "am" => Word::AmPm(0),
                "pm" => Word::AmPm(12),
                "ut" | "utc" | "z" | "gmt" => Word::Zone(0),
                "cdt" | "est" => Word::Zone(-5),
                "cst" | "mdt" => Word::Zone(-6),
                "edt" => Word::Zone(-4),
                "mst" | "pdt" => Word::Zone(-7),
                "pst" => Word::Zone(-8),
                "t" => Word::T,
                _ => Word::Other,
            };
            return Token::Word(word, len);
        }
        if white(c) {
            return Token::White;
        }
        if c == '(' {
            let mut depth = 1;
            while depth > 0 && self.at < self.c.len() {
                match self.c[self.at] {
                    '(' => depth += 1,
                    ')' => depth -= 1,
                    _ => {}
                }
                self.at += 1;
            }
        }
        Token::Unknown
    }
    fn take(&mut self) -> Token {
        let next = self.scan();
        std::mem::replace(&mut self.next, next)
    }
    fn skip(&mut self, c: char) -> bool {
        let hit = self.next == Token::Symbol(c);
        if hit {
            self.take();
        }
        hit
    }
    fn milliseconds(token: Token) -> Option<i64> {
        let Token::Number(n, len) = token else { return None };
        Some(match len {
            1 => n * 100,
            2 => n * 10,
            _ => n / 10i64.pow(len.min(9) as u32 - 3),
        })
    }
    /// The ISO form; what it returns is the first token it did not handle.
    fn es5(&mut self) -> Token {
        if let Some(sign) = self.next.sign() {
            let token = self.take();
            let Some(year) = self.next.fixed(6, i64::MAX) else { return token };
            self.take();
            if sign < 0 && year == 0 {
                return token;
            }
            self.day.push(sign * year);
        } else if let Some(year) = self.next.fixed(4, i64::MAX) {
            self.take();
            self.day.push(year);
        } else {
            return self.take();
        }
        for max in [12, 31] {
            if !self.skip('-') {
                break;
            }
            match self.next.fixed(2, max) {
                Some(n) if n > 0 => self.day.push(n),
                _ => return self.take(),
            }
            self.take();
        }
        if !matches!(self.next, Token::Word(Word::T, _)) {
            if self.next != Token::End {
                return self.take();
            }
        } else {
            self.take();
            if self.es5_time().is_none() || self.next != Token::End {
                return Token::Invalid;
            }
        }
        if self.sign.is_none() && self.time.is_empty() {
            (self.sign, self.tz_hour, self.tz_minute) = (Some(1), Some(0), Some(0));
        }
        self.iso = true;
        Token::End
    }
    fn es5_time(&mut self) -> Option<()> {
        let hour = self.next.fixed(2, 24)?;
        self.take();
        self.time.push(hour);
        let max = if hour == 24 { 0 } else { 59 };
        if !self.skip(':') {
            return None;
        }
        self.time.push(self.next.fixed(2, max)?);
        self.take();
        if self.skip(':') {
            self.time.push(self.next.fixed(2, max)?);
            self.take();
            if self.skip('.') {
                if hour == 24 && !matches!(self.next, Token::Number(0, _)) {
                    return None;
                }
                let fraction = self.take();
                self.time.push(Self::milliseconds(fraction)?);
            }
        }
        if self.next.is_z() {
            self.take();
            (self.sign, self.tz_hour, self.tz_minute) = (Some(1), Some(0), Some(0));
        } else if let Some(sign) = self.next.sign() {
            self.take();
            self.sign = Some(sign);
            if let Some(both) = self.next.fixed(4, 2359).filter(|n| n % 100 < 60) {
                self.take();
                (self.tz_hour, self.tz_minute) = (Some(both / 100), Some(both % 100));
            } else {
                self.tz_hour = Some(self.next.fixed(2, 23)?);
                self.take();
                if !self.skip(':') {
                    return None;
                }
                self.tz_minute = Some(self.next.fixed(2, 59)?);
                self.take();
            }
        }
        Some(())
    }
    fn time_expects(&self, n: i64) -> bool {
        match self.time.len() {
            1 | 2 => n < 60,
            3 => n < 1000,
            _ => false,
        }
    }
    fn run(mut self) -> Option<f64> {
        let mut token = self.es5();
        if token == Token::Invalid {
            return None;
        }
        let mut read_number = !self.day.is_empty();
        while token != Token::End {
            match token {
                Token::Number(n, _) => {
                    read_number = true;
                    if self.skip(':') {
                        if self.skip(':') {
                            if !self.time.is_empty() {
                                return None;
                            }
                            self.time.extend([n, 0]);
                        } else {
                            if self.time.len() >= 4 {
                                return None;
                            }
                            self.time.push(n);
                            self.skip('.');
                        }
                    } else if self.next == Token::Symbol('.') && self.time_expects(n) {
                        self.take();
                        self.time.push(n);
                        let fraction = self.take();
                        self.finish_time(Self::milliseconds(fraction)?);
                    } else if self.tz_hour.is_some() && self.tz_minute.is_none() && n < 60 {
                        self.tz_minute = Some(n);
                    } else if self.time_expects(n) {
                        self.finish_time(n);
                        if !(matches!(self.next, Token::End | Token::White) || self.next.is_z() || self.next.sign().is_some()) {
                            return None;
                        }
                    } else {
                        if self.day.len() >= 3 {
                            return None;
                        }
                        self.day.push(n);
                        self.skip('-');
                    }
                }
                Token::Word(word, _) => match word {
                    Word::AmPm(v) if !self.time.is_empty() => self.hour_offset = Some(v),
                    Word::Month(m) => {
                        self.month = Some(m);
                        self.skip('-');
                    }
                    Word::Zone(hours) if read_number => {
                        (self.sign, self.tz_hour, self.tz_minute) = (Some(if hours < 0 { -1 } else { 1 }), Some(hours.abs()), Some(0));
                    }
                    _ => {
                        if read_number || matches!(self.next, Token::Number(..)) {
                            return None;
                        }
                    }
                },
                Token::Symbol('+' | '-') if (self.tz_hour == Some(0) && self.tz_minute == Some(0)) || !self.time.is_empty() => {
                    self.sign = token.sign();
                    let (mut n, mut len) = (0, 0);
                    if let Token::Number(v, l) = self.next {
                        self.take();
                        (n, len) = (v, l);
                    }
                    read_number = true;
                    (self.tz_hour, self.tz_minute) = match len {
                        _ if self.next == Token::Symbol(':') => (Some(n), None),
                        1 | 2 => (Some(n), Some(0)),
                        3 | 4 => (Some(n / 100), Some(n % 100)),
                        _ => return None,
                    };
                }
                Token::Symbol('+' | '-' | ')') if read_number => return None,
                _ => {}
            }
            token = self.take();
        }
        self.value()
    }
    fn finish_time(&mut self, n: i64) {
        self.time.push(n);
        self.time.resize(4, 0);
    }
    fn value(mut self) -> Option<f64> {
        if self.day.is_empty() {
            return None;
        }
        self.day.resize(3, 1);
        let is_day = |n: i64| (1..=31).contains(&n);
        let [a, b, c] = [self.day[0], self.day[1], self.day[2]];
        let (mut year, month, day) = match self.month {
            None if self.iso || !is_day(a) => (a, b, c),
            None => (c, a, b),
            Some(m) if !is_day(a) => (a, m, b),
            Some(m) => (b, m, a),
        };
        if !self.iso {
            year += match year {
                0..=49 => 2000,
                50..=99 => 1900,
                _ => 0,
            };
        }
        if !(1..=12).contains(&month) || !is_day(day) {
            return None;
        }
        self.time.resize(4, 0);
        let (mut hour, minute, second, ms) = (self.time[0], self.time[1], self.time[2], self.time[3]);
        if let Some(offset) = self.hour_offset {
            if !(0..=12).contains(&hour) {
                return None;
            }
            hour = hour % 12 + offset;
        }
        if (hour > 23 || minute > 59 || second > 59 || ms > 999) && (hour != 24 || minute > 0 || second > 0 || ms > 0) {
            return None;
        }
        let wall = make(year as f64, (month - 1) as f64, day as f64, hour as f64, minute as f64, second as f64, ms as f64);
        let at = match self.sign {
            Some(sign) => wall - (sign * (self.tz_hour.unwrap_or(0) * 60 + self.tz_minute.unwrap_or(0))) as f64 * 60_000.0,
            None => to_utc(&local_zone(), wall),
        };
        Some(clip(at)).filter(|t| !t.is_nan())
    }
}
