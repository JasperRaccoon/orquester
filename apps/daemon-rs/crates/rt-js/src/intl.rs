//! `localeCompare`, `toLocaleString`, `Intl.DateTimeFormat`, `Intl.Segmenter`.
use crate::date::{Date, Zone, local_zone};
use icu_collator::options::{CaseLevel, CollatorOptions as IcuOptions, Strength};
use icu_collator::preferences::CollationNumericOrdering;
use icu_collator::{Collator, CollatorBorrowed, CollatorPreferences};
use icu_locale::Locale;
use rt_core::{Error, Result};
use std::cell::OnceCell;
use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::sync::Mutex;

// ---------------------------------------------------------------- collation

/// `localeCompare`'s options. `sensitivity`: `"variant"` (default, also `""`), `"accent"`, `"case"` or `"base"`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct CollatorOptions {
    pub numeric: bool,
    pub sensitivity: &'static str,
}

/// The process's locale, as ICU finds it: `LC_ALL`, `LC_MESSAGES`, `LANG`; `en-US` for `C` and anything unreadable.
fn default_locale() -> Locale {
    ["LC_ALL", "LC_MESSAGES", "LANG"]
        .iter()
        .filter_map(|k| std::env::var(k).ok())
        .find(|v| !v.is_empty())
        .and_then(|v| Locale::try_from_str(&v.split(['.', '@']).next()?.replace('_', "-")).ok())
        .filter(|l| !l.id.language.is_unknown())
        .unwrap_or_else(|| Locale::try_from_str("en-US").unwrap_or(Locale::UNKNOWN))
}
fn collator(locale: &Locale, options: CollatorOptions) -> Option<CollatorBorrowed<'static>> {
    let mut prefs = CollatorPreferences::from(locale);
    if options.numeric {
        prefs.numeric_ordering = Some(CollationNumericOrdering::True);
    }
    let mut o = IcuOptions::default();
    let (strength, case) = match options.sensitivity {
        "base" => (Strength::Primary, CaseLevel::Off),
        "accent" => (Strength::Secondary, CaseLevel::Off),
        "case" => (Strength::Primary, CaseLevel::On),
        _ => (Strength::Tertiary, CaseLevel::Off),
    };
    o.strength = Some(strength);
    o.case_level = Some(case);
    Collator::try_new(prefs, o).ok()
}

struct Default_ {
    collator: Option<CollatorBorrowed<'static>>,
    /// Primary rank of each ASCII byte; 0 where the fast path does not apply.
    ranks: [u8; 128],
}
impl Default_ {
    fn new() -> Self {
        let locale = default_locale();
        let mut ranks = [0u8; 128];
        // Only where ASCII has no contractions or reordering of its own.
        if let ("en" | "es" | "de" | "fr" | "pt" | "it" | "nl", Some(base)) = (locale.id.language.as_str(), collator(&locale, CollatorOptions { numeric: false, sensitivity: "base" })) {
            let mut all: Vec<u8> = (0x20..0x7F).chain([b'\t', b'\n', b'\r']).collect();
            let compare = |a: u8, b: u8| base.compare((a as char).encode_utf8(&mut [0; 4]), (b as char).encode_utf8(&mut [0; 4]));
            all.sort_by(|a, b| compare(*a, *b));
            let mut rank = 1;
            for (i, c) in all.iter().enumerate() {
                if i > 0 && compare(all[i - 1], *c) != Ordering::Equal {
                    rank += 1;
                }
                ranks[*c as usize] = rank;
            }
        }
        Default_ { collator: collator(&locale, CollatorOptions::default()), ranks }
    }
    fn ascii(&self, a: &str, b: &str) -> Option<Ordering> {
        let (a, b) = (a.as_bytes(), b.as_bytes());
        let mut case = Ordering::Equal;
        let rank = |c: u8| self.ranks.get(c as usize).copied().filter(|r| *r > 0);
        let mut primary = Ordering::Equal;
        for (x, y) in a.iter().zip(b) {
            if x == y && x.is_ascii_graphic() {
                continue;
            }
            let (p, q) = (rank(*x)?, rank(*y)?);
            if primary == Ordering::Equal {
                primary = p.cmp(&q);
                if case == Ordering::Equal && p == q {
                    // The same letter: lower case first.
                    case = y.cmp(x);
                }
            }
        }
        let shared = a.len().min(b.len());
        for c in a[shared..].iter().chain(&b[shared..]) {
            rank(*c)?;
        }
        Some(primary.then(a.len().cmp(&b.len())).then(case))
    }
}

/// `a.localeCompare(b)`: ICU's order (`apple < Banana < cherry`), punctuation before digits before letters.
/// The TS idiom `(a, b) => a.name.localeCompare(b.name)` is `sort_by(list, |a, b| locale_compare(&a.name, &b.name))`.
pub fn locale_compare(a: &str, b: &str) -> Ordering {
    thread_local!(static DEFAULT: OnceCell<Default_> = const { OnceCell::new() });
    if a == b {
        return Ordering::Equal;
    }
    DEFAULT.with(|d| {
        let d = d.get_or_init(Default_::new);
        d.ascii(a, b).unwrap_or_else(|| match &d.collator {
            Some(c) => c.compare(a, b),
            None => crate::str16::compare(a, b),
        })
    })
}
/// `a.localeCompare(b, locale, options)`; `locale` `""` is the default one. An unknown locale is an error in JS, the default here.
pub fn locale_compare_with(a: &str, b: &str, locale: &str, options: CollatorOptions) -> Ordering {
    thread_local!(static CACHE: std::cell::RefCell<Vec<(String, CollatorOptions, Option<CollatorBorrowed<'static>>)>> = const { std::cell::RefCell::new(Vec::new()) });
    CACHE.with(|cache| {
        let mut cache = cache.borrow_mut();
        let at = cache.iter().position(|(l, o, _)| l == locale && *o == options).unwrap_or_else(|| {
            let l = Locale::try_from_str(locale).ok().filter(|_| !locale.is_empty()).unwrap_or_else(default_locale);
            cache.push((locale.to_owned(), options, collator(&l, options)));
            cache.len() - 1
        });
        cache[at].2.as_ref().map_or_else(|| crate::str16::compare(a, b), |c| c.compare(a, b))
    })
}

// ---------------------------------------------------------------- numbers

/// `n.toLocaleString("en-US")`: `1,234,567.891`, at most three decimals.
pub fn to_locale_string(n: f64) -> String {
    format_number(n, 0, 3)
}
/// `n.toLocaleString("en-US", { minimumFractionDigits, maximumFractionDigits })`.
pub fn format_number(n: f64, min_fraction: usize, max_fraction: usize) -> String {
    if n.is_nan() {
        return "NaN".into();
    }
    let sign = if n.is_sign_negative() { "-" } else { "" };
    if n.is_infinite() {
        return format!("{sign}∞");
    }
    // ICU rounds the shortest decimal form, not the exact binary value.
    let text = crate::num::to_string(n.abs());
    let (mantissa, exponent) = text.split_once('e').unwrap_or((&text, "0"));
    let whole = mantissa.find('.').unwrap_or(mantissa.len());
    let mut digits: Vec<u8> = mantissa.bytes().filter(u8::is_ascii_digit).map(|b| b - b'0').collect();
    let mut point = exponent.parse::<i64>().unwrap_or(0) + whole as i64;
    while point < 1 {
        digits.insert(0, 0);
        point += 1;
    }
    let keep = point as usize + max_fraction;
    if digits.len() > keep {
        let up = digits[keep] >= 5;
        digits.truncate(keep);
        if up {
            let mut i = keep;
            loop {
                if i == 0 {
                    digits.insert(0, 1);
                    point += 1;
                    break;
                }
                i -= 1;
                if digits[i] < 9 {
                    digits[i] += 1;
                    break;
                }
                digits[i] = 0;
            }
        }
    }
    let point = point as usize;
    digits.resize(digits.len().max(point + min_fraction), 0);
    while digits.len() > point + min_fraction && digits.last() == Some(&0) {
        digits.pop();
    }
    let mut out = String::from(sign);
    for (i, d) in digits.iter().enumerate() {
        if i == point {
            out.push('.');
        } else if i > 0 && i < point && (point - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push((b'0' + d) as char);
    }
    out
}

// ---------------------------------------------------------------- dates

/// Whether `new Intl.DateTimeFormat("en-US", { timeZone })` accepts `name`.
pub fn is_valid_time_zone(name: &str) -> bool {
    Zone::find(name).is_some()
}
/// `Intl.DateTimeFormat().resolvedOptions().timeZone`: the local zone's name.
pub fn local_time_zone() -> String {
    local_zone().name().to_owned()
}

/// `Intl.DateTimeFormat`'s options with their JS values; `""` is a field left out. With no field at all it is `M/D/YYYY`.
#[derive(Clone, Debug, Default)]
pub struct DateTimeFormatOptions {
    /// `None` is the local zone.
    pub time_zone: Option<String>,
    /// `"short"` or `"long"`.
    pub weekday: &'static str,
    /// `"numeric"` or `"2-digit"`.
    pub year: &'static str,
    /// `"numeric"`, `"2-digit"`, `"short"` or `"long"`.
    pub month: &'static str,
    /// `"numeric"` or `"2-digit"`.
    pub day: &'static str,
    /// `"numeric"` or `"2-digit"`.
    pub hour: &'static str,
    /// `"numeric"` or `"2-digit"`.
    pub minute: &'static str,
    /// `"numeric"` or `"2-digit"`.
    pub second: &'static str,
    /// `"h23"` for a 24-hour clock; `""` and `"h12"` give AM and PM.
    pub hour_cycle: &'static str,
}
/// One piece of `formatToParts`: `kind` is JS's `type` (`"year"`, `"hour"`, `"dayPeriod"`, `"literal"`, …).
#[derive(Clone, Debug, PartialEq)]
pub struct DateTimeFormatPart {
    pub kind: &'static str,
    pub value: String,
}
/// `Intl.DateTimeFormat` for `en-US`, the only locale the daemon formats dates in.
#[derive(Clone, Debug)]
pub struct DateTimeFormat {
    options: DateTimeFormatOptions,
    zone: Zone,
}
impl DateTimeFormat {
    /// `new Intl.DateTimeFormat("en-US", options)`; `RangeError: Invalid time zone specified: …` for an unknown zone.
    pub fn new(options: DateTimeFormatOptions) -> Result<Self> {
        let zone = match &options.time_zone {
            None => local_zone(),
            Some(name) => Zone::find(name).ok_or_else(|| Error::range_error(format!("Invalid time zone specified: {name}")))?,
        };
        Ok(Self { options, zone })
    }
    /// `format.resolvedOptions().timeZone`.
    pub fn time_zone(&self) -> &str {
        self.zone.name()
    }
    /// The zone, for arithmetic with `Zone::offset_seconds`.
    pub fn zone(&self) -> &Zone {
        &self.zone
    }
    /// `format.formatToParts(ms)`; `RangeError: Invalid time value` for `NaN`.
    pub fn format_to_parts(&self, ms: f64) -> Result<Vec<DateTimeFormatPart>> {
        let f = Date::new(ms).fields_in(&self.zone).ok_or_else(|| Error::range_error("Invalid time value"))?;
        let mut o = self.options.clone();
        if [o.weekday, o.year, o.month, o.day, o.hour, o.minute, o.second].iter().all(|s| s.is_empty()) {
            (o.year, o.month, o.day) = ("numeric", "numeric", "numeric");
        }
        const MONTHS: [&str; 12] =
            ["January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December"];
        const DAYS: [&str; 7] = ["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"];
        let two = |n: i64, pad: bool| if pad { format!("{n:02}") } else { n.to_string() };
        let mut out: Vec<DateTimeFormatPart> = Vec::new();
        let add = |out: &mut Vec<DateTimeFormatPart>, before: &str, kind: &'static str, value: String| {
            if !out.is_empty() {
                out.push(DateTimeFormatPart { kind: "literal", value: before.into() });
            }
            out.push(DateTimeFormatPart { kind, value });
        };
        let named = matches!(o.month, "short" | "long");
        let weekday = || {
            let name = DAYS[f.weekday as usize];
            if o.weekday == "long" { name.to_owned() } else { name[..3].to_owned() }
        };
        let day_only = !o.day.is_empty() && o.month.is_empty() && o.year.is_empty();
        if !o.weekday.is_empty() && !day_only {
            add(&mut out, "", "weekday", weekday());
        }
        let mut separator = ", ";
        if !o.month.is_empty() {
            let name = MONTHS[f.month as usize];
            let value = match o.month {
                "long" => name.to_owned(),
                "short" => name[..3].to_owned(),
                style => two(f.month + 1, style == "2-digit"),
            };
            add(&mut out, separator, "month", value);
            separator = if named { " " } else { "/" };
        }
        if !o.day.is_empty() {
            add(&mut out, separator, "day", two(f.day, o.day == "2-digit"));
            separator = if named { ", " } else { "/" };
        }
        if !o.year.is_empty() {
            let year = if f.year > 0 { f.year } else { 1 - f.year };
            add(&mut out, separator, "year", if o.year == "2-digit" { format!("{:02}", year % 100) } else { year.to_string() });
        }
        if day_only && !o.weekday.is_empty() {
            add(&mut out, " ", "weekday", weekday());
        }
        let has_date = !(o.month.is_empty() && o.day.is_empty() && o.year.is_empty());
        let mut separator = if !has_date { " " } else if o.month == "long" { " at " } else { ", " };
        let h23 = o.hour_cycle == "h23";
        if !o.hour.is_empty() {
            let value = if h23 { two(f.hours, true) } else { two((f.hours + 11) % 12 + 1, o.hour == "2-digit") };
            add(&mut out, separator, "hour", value);
            separator = ":";
        }
        if !o.minute.is_empty() {
            add(&mut out, separator, "minute", two(f.minutes, !o.hour.is_empty() || !o.second.is_empty()));
            separator = ":";
        }
        if !o.second.is_empty() {
            add(&mut out, separator, "second", two(f.seconds, !o.minute.is_empty()));
        }
        if !o.hour.is_empty() && !h23 {
            add(&mut out, "\u{202F}", "dayPeriod", if f.hours < 12 { "AM" } else { "PM" }.into());
        }
        Ok(out)
    }
    /// `format.format(ms)`, and `date.toLocaleDateString("en-US", options)`. V8 puts a plain space before AM and PM
    /// here, a narrow no-break one in `formatToParts`.
    pub fn format(&self, ms: f64) -> Result<String> {
        Ok(self.format_to_parts(ms)?.into_iter().map(|p| p.value.replace('\u{202F}', " ")).collect())
    }
}
/// `parts.find((p) => p.type === kind)?.value ?? ""`.
pub fn part<'p>(parts: &'p [DateTimeFormatPart], kind: &str) -> &'p str {
    parts.iter().find(|p| p.kind == kind).map_or("", |p| &p.value)
}

// ---------------------------------------------------------------- segments

/// `new Intl.Segmenter(undefined, { granularity: "grapheme" }).segment(s)`: the user-perceived characters.
pub fn graphemes(s: &str) -> impl Iterator<Item = &str> {
    unicode_segmentation::UnicodeSegmentation::graphemes(s, true)
}
