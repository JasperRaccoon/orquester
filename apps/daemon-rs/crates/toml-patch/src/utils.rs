//! Port of `utils.ts`: comparisons and the stable text form the diff works on.
use crate::date_format::TomlDate;
use crate::js::{number_to_string, quote_json};
use crate::value::{MAX_SAFE_INTEGER, TomlValue};
use rt_core::Result;
use std::cmp::Ordering;

/// A lazily compiled JavaScript regular expression.
macro_rules! re {
    ($pattern:expr) => {
        re!($pattern, "")
    };
    ($pattern:expr, $flags:expr) => {{
        static RE: std::sync::LazyLock<regress::Regex> =
            std::sync::LazyLock::new(|| regress::Regex::with_flags($pattern, $flags).expect("a valid literal pattern"));
        &*RE
    }};
}
pub(crate) use re;

/// Equality that keeps the sign of zero: TOML spells it (`0` against `-0.0`).
pub(crate) fn same_number(a: f64, b: f64) -> bool {
    a == b && a.is_sign_negative() == b.is_sign_negative()
}

pub(crate) fn is_negative_nan(value: f64) -> bool {
    value.is_nan() && value.is_sign_negative()
}

fn is_negative_zero(value: f64) -> bool {
    value == 0.0 && value.is_sign_negative()
}

/// A safe integer other than `-0`.
pub(crate) fn is_integer(value: f64) -> bool {
    value.fract() == 0.0 && value.abs() <= MAX_SAFE_INTEGER && !is_negative_zero(value)
}

pub(crate) fn is_basic_string(raw: &str) -> bool {
    raw.starts_with('"') && !raw.starts_with("\"\"\"")
}
pub(crate) fn is_multiline_basic_string(raw: &str) -> bool {
    raw.starts_with("\"\"\"")
}
pub(crate) fn is_literal_string(raw: &str) -> bool {
    raw.starts_with('\'') && !raw.starts_with("'''")
}
pub(crate) fn is_multiline_literal_string(raw: &str) -> bool {
    raw.starts_with("'''")
}

#[derive(PartialEq)]
enum RenderedKind {
    Date,
    Time,
    Offset,
    Datetime,
}

fn date_kind(iso: &str) -> RenderedKind {
    if re!(r"^\d{4}-\d{2}-\d{2}$").find(iso).is_some() {
        RenderedKind::Date
    } else if re!(r"^\d{2}:\d{2}:\d{2}(?:\.\d+)?$").find(iso).is_some() {
        RenderedKind::Time
    } else if re!(r"(?:[Zz]|[+-]\d{2}:\d{2})$").find(iso).is_some() {
        RenderedKind::Offset
    } else {
        RenderedKind::Datetime
    }
}

/// The digits a rendered date spells out beyond its millisecond part, trailing zeros removed; `None` when it only
/// carries what a `Date` holds, which is compatible with whatever fraction the document spelled.
fn sub_millisecond_digits(value: &TomlDate, iso: &str) -> Option<String> {
    let digits = re!(r"\.(\d+)")
        .find(iso)
        .and_then(|m| m.group(1))
        .map_or("", |r| &iso[r])
        .trim_end_matches('0')
        .to_owned();
    let ms = value.get_time().rem_euclid(1000.0) as i64;
    let exact = if ms == 0 { 0 } else { format!("{ms:03}").trim_end_matches('0').len() };
    (digits.len() > exact).then_some(digits)
}

/// Compares by instant, kind and sub-millisecond digits, never by rendered text as a whole.
pub(crate) fn dates_equal(a: &TomlDate, b: &TomlDate) -> Result<bool> {
    if a.get_time() != b.get_time() {
        return Ok(false);
    }
    let (iso_a, iso_b) = (a.to_iso_string()?, b.to_iso_string()?);
    if date_kind(&iso_a) != date_kind(&iso_b) {
        return Ok(false);
    }
    Ok(match (sub_millisecond_digits(a, &iso_a), sub_millisecond_digits(b, &iso_b)) {
        (Some(a), Some(b)) => a == b,
        _ => true,
    })
}

/// How `Array.prototype.sort` orders strings: by UTF-16 code unit.
pub(crate) fn compare_utf16(a: &str, b: &str) -> Ordering {
    if a.is_ascii() || b.is_ascii() { a.cmp(b) } else { a.encode_utf16().cmp(b.encode_utf16()) }
}

pub(crate) fn stable_stringify(value: &TomlValue) -> Result<String> {
    let mut out = String::new();
    write_stable(value, &mut out)?;
    Ok(out)
}

fn write_stable(value: &TomlValue, out: &mut String) -> Result<()> {
    match value {
        TomlValue::Table(table) => {
            let mut entries: Vec<_> = table.iter().collect();
            entries.sort_by(|a, b| compare_utf16(a.0, b.0));
            out.push('{');
            for (i, (key, value)) in entries.into_iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&quote_json(key));
                out.push(':');
                write_stable(value, out)?;
            }
            out.push('}');
        }
        TomlValue::Array(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_stable(item, out)?;
            }
            out.push(']');
        }
        TomlValue::Date(date) => out.push_str(&quote_json(&date.to_iso_string()?)),
        TomlValue::BigInt(big) => out.push_str(&format!("{big}n")),
        // Non-finite numbers would all be `null` in JSON; the sign bit keeps every one apart.
        TomlValue::Number(n) if !n.is_finite() => {
            out.push(if n.is_sign_negative() { '-' } else { '+' });
            out.push_str(&number_to_string(*n));
        }
        TomlValue::Number(n) if is_negative_zero(*n) => out.push_str("-0"),
        TomlValue::Number(n) => out.push_str(&number_to_string(*n)),
        TomlValue::String(s) => out.push_str(&quote_json(s)),
        TomlValue::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        TomlValue::Null => out.push_str("null"),
    }
    Ok(())
}
