//! Port of `date-format.ts`: the four TOML date kinds, held as a JS time value plus how the source spelled them.
use crate::js::is_ws;
use crate::utils::re;
use crate::value::TomlTable;
use rt_core::{Error, Result};
use std::fmt;

/// Which of the `Date` classes a value is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DateKind {
    /// A plain JS `Date`.
    Date,
    LocalDate,
    LocalTime,
    LocalDateTime,
    OffsetDateTime,
}

/// A JS `Date` or one of the package's subclasses (`LocalDate`, `LocalTime`, `LocalDateTime`, `OffsetDateTime`).
#[derive(Clone, Debug, PartialEq)]
pub struct TomlDate {
    time: f64,
    kind: DateKind,
    use_space_separator: bool,
    original_offset: Option<String>,
    original_format: String,
}

impl TomlDate {
    fn of(kind: DateKind, time: f64) -> Self {
        Self { time, kind, use_space_separator: false, original_offset: None, original_format: String::new() }
    }
    /// `new Date(ms)`.
    pub fn new(ms: f64) -> Self {
        let valid = ms.is_finite() && ms.abs() <= 8.64e15;
        Self::of(DateKind::Date, if valid { ms.trunc() } else { f64::NAN })
    }
    /// `new LocalDate("1979-05-27")`.
    pub fn local_date(value: &str) -> Self {
        // `createDateWithOriginalFormat` can pass a whole `date time` text; the date part is what it reads.
        Self::of(DateKind::LocalDate, parse_iso(&value.replacen(' ', "T", 1)))
    }
    /// `new LocalTime("07:32:00.999")`.
    pub fn local_time(value: &str) -> Self {
        let has_seconds = re!(r":\d{2}:\d{2}").find(value).is_some();
        let text = format!("0000-01-01T{value}{}Z", if has_seconds { "" } else { ":00" });
        Self { original_format: value.into(), ..Self::of(DateKind::LocalTime, parse_iso(&text)) }
    }
    /// `new LocalDateTime("1979-05-27T07:32:00", useSpaceSeparator)`.
    pub fn local_date_time(value: &str, use_space_separator: bool) -> Self {
        let time = parse_iso(&format!("{}Z", with_seconds(value).replacen(' ', "T", 1)));
        Self { use_space_separator, original_format: value.into(), ..Self::of(DateKind::LocalDateTime, time) }
    }
    /// `new OffsetDateTime("1979-05-27T07:32:00-07:00", useSpaceSeparator)`.
    pub fn offset_date_time(value: &str, use_space_separator: bool) -> Self {
        Self {
            use_space_separator,
            original_offset: trailing_offset(value),
            original_format: value.into(),
            ..Self::of(DateKind::OffsetDateTime, parse_iso(&with_seconds(value).replacen(' ', "T", 1)))
        }
    }
    /// Which class it is.
    pub fn kind(&self) -> DateKind {
        self.kind
    }
    /// `date.getTime()`: ms since the epoch, NaN when invalid.
    pub fn get_time(&self) -> f64 {
        self.time
    }
    /// `new Date(date.getTime())`: the plain `Date` that `parse` of the package's older API returned.
    pub fn to_plain(&self) -> Self {
        Self::of(DateKind::Date, self.time)
    }
    /// `Object.entries(date)`: what a date asked for as a table shows.
    pub(crate) fn own_properties(&self) -> TomlTable {
        let mut fields = TomlTable::new();
        if matches!(self.kind, DateKind::LocalDateTime | DateKind::OffsetDateTime) {
            fields.insert("useSpaceSeparator", self.use_space_separator);
        }
        if let Some(offset) = &self.original_offset {
            fields.insert("originalOffset", offset.as_str());
        }
        if !matches!(self.kind, DateKind::Date | DateKind::LocalDate) {
            fields.insert("originalFormat", self.original_format.as_str());
        }
        fields
    }
    /// `date.toISOString()`: the TOML spelling for the subclasses, the ISO instant for a plain date (which throws
    /// JS's `RangeError` when invalid).
    pub fn to_iso_string(&self) -> Result<String> {
        let sep = if self.use_space_separator { ' ' } else { 'T' };
        Ok(match self.kind {
            DateKind::Date => plain_iso(self.time)?,
            DateKind::LocalDate => Parts::of(self.time).date(),
            DateKind::LocalTime => {
                let p = Parts::of(self.time);
                format!("{}{}", p.time(), fmt_ms(&p, &self.original_format, false))
            }
            DateKind::LocalDateTime => {
                let p = Parts::of(self.time);
                format!("{}{sep}{}{}", p.date(), p.time(), fmt_ms(&p, &self.original_format, false))
            }
            DateKind::OffsetDateTime => match &self.original_offset {
                Some(offset) => {
                    let p = Parts::of(self.time + parse_offset_minutes(offset) * 60000.0);
                    let ms = fmt_ms(&p, &self.original_format, true);
                    format!("{}{sep}{}{ms}{offset}", p.date(), p.time())
                }
                None => plain_iso(self.time)?.replacen('T', &sep.to_string(), 1),
            },
        })
    }
}

/// The ISO text, or `Invalid Date`.
impl fmt::Display for TomlDate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_iso_string().unwrap_or_else(|_| "Invalid Date".into()))
    }
}

/// TOML 1.1 allows the seconds to be omitted; `Date` needs them before an offset.
fn with_seconds(value: &str) -> String {
    if re!(r"\d{2}:\d{2}:\d{2}").find(value).is_some() {
        return value.into();
    }
    match re!(r"(\d{2}:\d{2})([\s\-+TZ]|$)").find(value).and_then(|m| m.group(1)) {
        Some(r) => format!("{}:00{}", &value[..r.end], &value[r.end..]),
        None => value.into(),
    }
}

fn trailing_offset(value: &str) -> Option<String> {
    let m = re!(r"([+-]\d{2}:\d{2}|[Zz])$").find(value)?;
    let text = &value[m.range()];
    Some(if text == "z" { "Z".into() } else { text.into() })
}

/// UTC date/time parts as zero-padded text; `NaN` text for an invalid date, as `String(NaN).padStart(..)` gives.
struct Parts {
    year: String,
    month: String,
    day: String,
    hours: String,
    minutes: String,
    seconds: String,
    /// `None` is NaN.
    ms: Option<i64>,
}

impl Parts {
    fn of(time: f64) -> Self {
        if !time.is_finite() || time.abs() > 8.64e15 {
            let nan = || "NaN".to_owned();
            return Self {
                year: "0NaN".into(),
                month: nan(),
                day: nan(),
                hours: nan(),
                minutes: nan(),
                seconds: nan(),
                ms: None,
            };
        }
        let time = time as i64;
        let (y, m, d) = civil_from_days(time.div_euclid(86_400_000));
        let rest = time.rem_euclid(86_400_000);
        Self {
            // `padStart` does not know about the sign.
            year: format!("{:0>4}", y.to_string()),
            month: format!("{m:02}"),
            day: format!("{d:02}"),
            hours: format!("{:02}", rest / 3_600_000),
            minutes: format!("{:02}", rest / 60_000 % 60),
            seconds: format!("{:02}", rest / 1000 % 60),
            ms: Some(rest % 1000),
        }
    }
    fn date(&self) -> String {
        format!("{}-{}-{}", self.year, self.month, self.day)
    }
    fn time(&self) -> String {
        format!("{}:{}:{}", self.hours, self.minutes, self.seconds)
    }
    /// `String(ms).padStart(3, "0")`.
    fn ms3(&self) -> String {
        self.ms.map_or_else(|| "NaN".into(), |ms| format!("{ms:03}"))
    }
    /// The digits needed to write the millisecond count exactly, "" on the whole second.
    fn fraction_digits(&self) -> String {
        self.ms3().trim_end_matches('0').to_owned()
    }
}

/// The fraction that ends the raw text, or that precedes its offset; "" when there is none.
fn source_fraction(raw: &str, before_offset: bool) -> Option<&str> {
    let mut text = raw.trim_end_matches(is_ws);
    if before_offset {
        text = match re!(r"(?:[Zz]|[+-]\d{2}:\d{2})$").find(text) {
            Some(m) => &text[..m.start()],
            None => return None,
        };
    }
    let head = text.trim_end_matches(|c: char| c.is_ascii_digit());
    let digits = &text[head.len()..];
    (head.ends_with('.') && !digits.is_empty()).then_some(digits)
}

/// Writes `digits` at the width the source declared: zeros past its own significant digits are padding to keep,
/// significant extra digits are a precision the new value does not have.
fn format_fraction(digits: &str, raw: &str, before_offset: bool) -> String {
    let source = source_fraction(raw, before_offset).unwrap_or("");
    let declared_padding = source.len() > source.trim_end_matches('0').len();
    let width = if declared_padding { source.len().max(digits.len()) } else { digits.len() };
    if width == 0 { String::new() } else { format!(".{digits:0<width$}") }
}

/// The fractional-second suffix: the whole source fraction while its leading digits still match the value (so
/// sub-millisecond digits survive), the digits the value needs otherwise.
fn fmt_ms(p: &Parts, raw: &str, before_offset: bool) -> String {
    let digits = p.fraction_digits();
    if raw.contains('.') {
        if let Some(source) = source_fraction(raw, before_offset).filter(|s| s.starts_with(&p.ms3())) {
            return format!(".{source}");
        }
        return format_fraction(&digits, raw, before_offset);
    }
    if digits.is_empty() { digits } else { format!(".{digits}") }
}

/// The fraction to write for `value` when the source wrote `raw`: digits the value spells beyond the millisecond
/// win, everything else keeps the document's spelling.
fn fraction_suffix(value: &TomlDate, p: &Parts, raw: &str, before_offset: bool) -> Result<String> {
    let iso = value.to_iso_string()?;
    let spelled = re!(r"\.(\d+)").find(&iso).and_then(|m| m.group(1)).map_or("", |r| &iso[r]).trim_end_matches('0');
    if spelled.len() > p.fraction_digits().len() {
        return Ok(format_fraction(spelled, raw, before_offset));
    }
    Ok(fmt_ms(p, raw, before_offset))
}

fn parse_offset_minutes(offset: &str) -> f64 {
    if offset == "Z" {
        return 0.0;
    }
    let sign = if offset.starts_with('+') { 1.0 } else { -1.0 };
    let (h, m) = offset.get(1..).and_then(|t| t.split_once(':')).unwrap_or(("", ""));
    let n = |t: &str| t.parse::<f64>().unwrap_or(f64::NAN);
    sign * (n(h) * 60.0 + n(m))
}

/// Pads the fractional seconds of a rendered date/time to at least `minimum` digits, writing omitted seconds.
/// Never drops a digit; a date-only value and a non-positive count are left alone.
pub(crate) fn pad_fractional_seconds(raw: &str, minimum: i64) -> String {
    if minimum <= 0 {
        return raw.into();
    }
    let Some(m) = re!(r"(\d{2}:\d{2})(?::(\d{2}))?(?:\.(\d+))?").find(raw) else {
        return raw.into();
    };
    let group = |i: usize| m.group(i).map(|r| &raw[r]);
    let written = group(3).unwrap_or("");
    let minimum = minimum as usize;
    if written.len() >= minimum {
        return raw.into();
    }
    format!(
        "{}{}:{}.{written:0<minimum$}{}",
        &raw[..m.start()],
        group(1).unwrap_or(""),
        group(2).unwrap_or("00"),
        &raw[m.end()..]
    )
}

pub(crate) fn is_date_only(raw: &str) -> bool {
    re!(r"^\d{4}-\d{2}-\d{2}$").find(raw).is_some()
}
pub(crate) fn is_time_only(raw: &str) -> bool {
    re!(r"^\d{2}:\d{2}(?::\d{2})?(?:\.\d+)?$").find(raw).is_some()
}
pub(crate) fn is_local_datetime_t(raw: &str) -> bool {
    re!(r"^\d{4}-\d{2}-\d{2}[Tt]\d{2}:\d{2}(?::\d{2})?(?:\.\d+)?$").find(raw).is_some()
}
pub(crate) fn is_local_datetime_space(raw: &str) -> bool {
    re!(r"^\d{4}-\d{2}-\d{2} \d{2}:\d{2}(?::\d{2})?(?:\.\d+)?$").find(raw).is_some()
}
pub(crate) fn is_offset_datetime_t(raw: &str) -> bool {
    re!(r"^\d{4}-\d{2}-\d{2}[Tt]\d{2}:\d{2}(?::\d{2})?(?:\.\d+)?(?:[Zz]|[+-]\d{2}:\d{2})$").find(raw).is_some()
}
pub(crate) fn is_offset_datetime_space(raw: &str) -> bool {
    re!(r"^\d{4}-\d{2}-\d{2} \d{2}:\d{2}(?::\d{2})?(?:\.\d+)?(?:[Zz]|[+-]\d{2}:\d{2})$").find(raw).is_some()
}
/// Unanchored, and permissive about digit counts so malformed dates reach validation.
pub(crate) fn is_full_date(raw: &str) -> bool {
    re!(r"(\d{4})-(\d+)-(\d+)").find(raw).is_some()
}
pub(crate) fn is_full_time(raw: &str) -> bool {
    re!(r"(\d+):(\d+)(?::(\d+))?").find(raw).is_some()
}

/// Rebuilds `new_date` in the TOML format (kind, separator, offset, fraction width) `original_raw` was written in.
pub(crate) fn create_date_with_original_format(new_date: &TomlDate, original_raw: &str) -> Result<TomlDate> {
    let p = Parts::of(new_date.time);
    if is_date_only(original_raw) {
        // A value with a time of day upgrades the date.
        if p.time() != "00:00:00" || p.ms != Some(0) {
            if new_date.kind == DateKind::OffsetDateTime {
                return Ok(new_date.clone());
            }
            let iso = new_date.to_iso_string()?.replacen('Z', "", 1);
            return Ok(TomlDate::local_date_time(iso.strip_suffix(".000").unwrap_or(&iso), false));
        }
        let iso = new_date.to_iso_string()?;
        return Ok(TomlDate::local_date(iso.split('T').next().unwrap_or("")));
    }
    if is_time_only(original_raw) {
        // The text it is written with is its original format, so extra digits survive the next render.
        let ms = fraction_suffix(new_date, &p, original_raw, false)?;
        return Ok(TomlDate::local_time(&format!("{}{ms}", p.time())));
    }
    let space = is_local_datetime_space(original_raw);
    if space || is_local_datetime_t(original_raw) {
        let ms = fraction_suffix(new_date, &p, original_raw, false)?;
        let sep = if space { ' ' } else { 'T' };
        return Ok(TomlDate::local_date_time(&format!("{}{sep}{}{ms}", p.date(), p.time()), space));
    }
    let space = is_offset_datetime_space(original_raw);
    if space || is_offset_datetime_t(original_raw) {
        let offset = trailing_offset(original_raw).unwrap_or_else(|| "Z".into());
        let p = Parts::of(new_date.time + parse_offset_minutes(&offset) * 60000.0);
        let ms = fraction_suffix(new_date, &p, original_raw, true)?;
        let sep = if space { ' ' } else { 'T' };
        return Ok(TomlDate::offset_date_time(&format!("{}{sep}{}{ms}{offset}", p.date(), p.time()), space));
    }
    Ok(new_date.clone())
}

fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(m <= 2), m, doy - (153 * mp + 2) / 5 + 1)
}

fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468
}

/// `Date.prototype.toISOString` of a plain date.
fn plain_iso(time: f64) -> Result<String> {
    let p = Parts::of(time);
    if p.ms.is_none() {
        return Err(Error::range_error("Invalid time value"));
    }
    let year = match civil_from_days((time as i64).div_euclid(86_400_000)).0 {
        y @ 0..=9999 => format!("{y:04}"),
        y => format!("{}{:06}", if y < 0 { '-' } else { '+' }, y.abs()),
    };
    Ok(format!("{year}-{}-{}T{}.{}Z", p.month, p.day, p.time(), p.ms3()))
}

/// `Date.parse` of the ISO format, any letter case; NaN for everything else. A date-time without an offset counts
/// as UTC here (only `LocalDate` of a midnight value passes one, and reads back its date).
fn parse_iso(text: &str) -> f64 {
    try_parse_iso(text).filter(|t| t.abs() <= 8.64e15).unwrap_or(f64::NAN)
}

fn try_parse_iso(text: &str) -> Option<f64> {
    let m = re!(
        r"^(\d{4}|[+-]\d{6})(?:-(\d{2})(?:-(\d{2}))?)?(?:T(\d{2}):(\d{2})(?::(\d{2})(?:\.(\d+))?)?(Z|[+-]\d{2}:\d{2})?)?$",
        "i"
    )
    .find(text)?;
    let group = |i: usize| m.group(i).map(|r| &text[r]);
    let number = |i: usize, default: i64| group(i).map_or(Some(default), |t| t.parse::<i64>().ok());
    if group(1) == Some("-000000") {
        return None;
    }
    let (year, month, day) = (number(1, 0)?, number(2, 1)?, number(3, 1)?);
    let (hour, minute, second) = (number(4, 0)?, number(5, 0)?, number(6, 0)?);
    let ms: i64 = format!("{:0<3}", group(7).unwrap_or("")).get(..3)?.parse().ok()?;
    let leap = year % 4 == 0 && year % 100 != 0 || year % 400 == 0;
    let last_day = match month {
        2 => 28 + i64::from(leap),
        4 | 6 | 9 | 11 => 30,
        1..=12 => 31,
        _ => return None,
    };
    let midnight = hour == 24 && minute == 0 && second == 0 && ms == 0;
    if !(1..=last_day).contains(&day) || hour > 23 && !midnight || minute > 59 || second > 59 {
        return None;
    }
    let offset = group(8).map_or(0.0, |o| if o.eq_ignore_ascii_case("z") { 0.0 } else { parse_offset_minutes(o) });
    let days = days_from_civil(year, month, day);
    Some((days * 86_400_000 + hour * 3_600_000 + minute * 60_000 + second * 1000 + ms) as f64 - offset * 60_000.0)
}
