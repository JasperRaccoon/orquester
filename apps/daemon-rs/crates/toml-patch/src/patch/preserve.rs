//! Port of `patch.ts`, the part that keeps the spelling of what is replaced: string kinds, number styles, date formats,
//! key escapes and the spacing around the dots of a key.
use crate::cst::{Leaf, Node, NodeType};
use crate::date_format::{create_date_with_original_format, is_time_only, pad_fractional_seconds};
use crate::escape_preference::{EscapeMode, escape_string_content};
use crate::generate::generate_string;
use crate::js::{is_bare_key, len16, number_to_string, quote_json, to_exponential, to_fixed};
use crate::location::span;
use crate::toml_format::TomlFormat;
use crate::utils::re;
use crate::value::BigInt;
use crate::writer::shift_node_with;
use rt_core::Result;
use std::ops::Range;

/// The key's raw text in the escaping style of `existing_raw`.
pub(super) fn preserve_escaped_key_raw(existing_raw: &str, parts: &[String], upper_case: bool) -> String {
    let part = |p: &String| {
        if is_bare_key(p) {
            p.clone()
        } else {
            format!("\"{}\"", escape_string_content(p, existing_raw, EscapeMode::SinglelineBasic, upper_case))
        }
    };
    parts.iter().map(part).collect::<Vec<_>>().join(".")
}

/// The key's raw text with JSON quoting.
pub(super) fn json_key_raw(parts: &[String]) -> String {
    let part = |p: &String| if is_bare_key(p) { p.clone() } else { quote_json(p).replace('\u{7f}', "\\u007f") };
    parts.iter().map(part).collect::<Vec<_>>().join(".")
}

/// Gives a key-value a longer key: its `=` and the first line of its value move right.
pub(super) fn extend_key(key_value: &Node, parts: Vec<String>, raw: &str) -> Result<()> {
    let key = key_value.k();
    let delta = len16(raw) - len16(&key.raw());
    key.set_parts(parts);
    set_raw_and_end(&key, raw);
    key_value.equals.set(key_value.equals.get() + delta);
    shift_node_with(&key_value.v(), span(0, delta), true, false)?;
    if !key_value.is_multiline() {
        key_value.lm().end.column += delta;
    }
    Ok(())
}

/// Sets the raw text of a one-line node and the end that follows from it.
pub(super) fn set_raw_and_end(node: &Node, raw: &str) {
    node.set_raw(raw);
    let mut loc = node.lm();
    loc.end.column = loc.start.column + len16(raw);
}

/// The dots outside quotes.
fn dots(raw: &str) -> Vec<usize> {
    let mut found = Vec::new();
    let mut quote: Option<u8> = None;
    let mut escaped = false;
    for (index, byte) in raw.bytes().enumerate() {
        match quote {
            Some(b'"') if escaped => escaped = false,
            Some(b'"') if byte == b'\\' => escaped = true,
            Some(q) if byte == q => quote = None,
            Some(_) => {}
            None if byte == b'"' || byte == b'\'' => quote = Some(byte),
            None if byte == b'.' => found.push(index),
            None => {}
        }
    }
    found
}

/// The dots of the key with the blanks around them.
pub(super) fn dotted_key_separators(raw: &str) -> Vec<&str> {
    let b = raw.as_bytes();
    let blank = |c: &u8| *c == b' ' || *c == b'\t';
    let around = |dot: usize| -> Range<usize> {
        let before = b[..dot].iter().rev().take_while(|c| blank(c)).count();
        let after = b[dot + 1..].iter().take_while(|c| blank(c)).count();
        dot - before..dot + 1 + after
    };
    dots(raw).into_iter().map(|dot| &raw[around(dot)]).collect()
}

pub(super) fn preserve_dotted_key_spacing(key: &Node, style_raw: &str) {
    let separators = dotted_key_separators(style_raw);
    let Some(last) = separators.last() else { return };
    let raw = key.raw();
    let mut spaced = String::new();
    let mut start = 0;
    for (index, dot) in dots(&raw).into_iter().enumerate() {
        spaced.push_str(&raw[start..dot]);
        spaced.push_str(separators.get(index).unwrap_or(last));
        start = dot + 1;
    }
    spaced.push_str(&raw[start..]);
    set_raw_and_end(key, &spaced);
}

/// The digits after the point, before any exponent.
fn fraction_of(raw: &str) -> &str {
    let mantissa = raw.split(['e', 'E']).next().unwrap_or("");
    mantissa.split_once('.').map_or("", |(_, fraction)| fraction)
}

/// `1.0e11`, with at least `minimum_decimals` decimals.
fn render_exponent_notation(value: f64, minimum_decimals: i64, upper_case: bool) -> Result<String> {
    let (mantissa, exponent) = to_exponential(value);
    let decimals = minimum_decimals.max(fraction_of(&mantissa).len() as i64);
    let number: f64 = mantissa.parse().unwrap_or(f64::NAN);
    let mantissa = if decimals > 0 { to_fixed(number, decimals)? } else { number_to_string(number) };
    Ok(format!("{mantissa}{}{exponent}", if upper_case { 'E' } else { 'e' }))
}

/// How many digits the last `_` group has.
fn underscore_period(raw: &str) -> Option<usize> {
    let last = raw.rfind('_')?;
    Some(raw.len() - last - 1).filter(|period| *period > 0)
}

fn group_digits(digits: &str, period: Option<usize>) -> String {
    let Some(period) = period else { return digits.to_owned() };
    let first = digits.len() % period;
    let mut groups: Vec<&str> = Vec::new();
    if first > 0 {
        groups.push(&digits[..first]);
    }
    groups.extend((first..digits.len()).step_by(period).map(|at| &digits[at..at + period]));
    groups.join("_")
}

/// The integer with the radix, digit case and grouping of an existing literal; `None` when that is plain decimal, or
/// for a negative one that would need a prefix, which cannot carry a sign.
fn render_integer_like(value: &BigInt, existing_raw: &str) -> Option<String> {
    let period = underscore_period(existing_raw);
    let radix = match existing_raw.get(..2) {
        Some("0x") => 16,
        Some("0o") => 8,
        Some("0b") => 2,
        _ => 10,
    };
    if radix != 10 {
        if value.is_negative() {
            return None;
        }
        let mut digits = value.to_radix(radix);
        if radix == 16 && existing_raw.bytes().any(|b| matches!(b, b'A'..=b'F')) {
            digits = digits.to_uppercase();
        }
        return Some(format!("{}{}", &existing_raw[..2], group_digits(&digits, period)));
    }
    period?;
    let text = value.to_string();
    let digits = text.trim_start_matches('-');
    Some(format!("{}{}", if value.is_negative() { "-" } else { "" }, group_digits(digits, period)))
}

/// Applies the formatting of the existing value to its replacement.
pub(super) fn preserve_formatting(existing: &Node, replacement: &Node, format: &TomlFormat) -> Result<()> {
    let existing_raw = existing.raw();
    if let (true, Leaf::Str(value)) = (existing.is_string() && replacement.is_string(), replacement.leaf()) {
        let generated = generate_string(&value, Some(&existing_raw), format.escape_sequence_upper_case)?;
        replacement.set_raw(&generated.raw());
        replacement.set_loc(generated.loc());
    }

    if let (NodeType::DateTime, NodeType::DateTime, Leaf::Date(new_value)) =
        (existing.ty(), replacement.ty(), replacement.leaf())
    {
        // A bare local time cannot hold a real date: the replacement keeps its own format then. Local times are held
        // in the year 0.
        let has_date = new_value.get_time() >= YEAR_2;
        if !(is_time_only(&existing_raw) && has_date) {
            let formatted = create_date_with_original_format(&new_value, &existing_raw)?;
            let raw = pad_fractional_seconds(&formatted.to_iso_string()?, format.minimum_time_decimals);
            replacement.set_leaf(Leaf::Date(formatted));
            set_raw_and_end(replacement, &raw);
        }
    }

    let is_nan = |node: &Node| node.ty() == NodeType::Float && matches!(node.leaf(), Leaf::Num(n) if n.is_nan());
    if is_nan(existing) && is_nan(replacement) && existing.nan_sign.get().is_some() {
        replacement.nan_sign.set(Some('+'));
        replacement.set_raw("+nan");
    }

    if existing.ty() == NodeType::Integer && replacement.ty() == NodeType::Integer {
        let value = match replacement.leaf() {
            // Every digit of the double, as `BigInt(n)` has.
            Leaf::Num(n) => BigInt::parse(&format!("{n:.0}")),
            Leaf::Big(big) => Some(big),
            _ => None,
        };
        if let Some(raw) = value.and_then(|value| render_integer_like(&value, &existing_raw)) {
            set_raw_and_end(replacement, &raw);
        }
    }

    // A round float (`1.0`, `1.00`, `1.0e10`) keeps its decimals when the new value is whole; an exponent is kept.
    let numeric = matches!(replacement.ty(), NodeType::Integer | NodeType::Float);
    if let (NodeType::Float, true, Leaf::Num(value)) = (existing.ty(), numeric, replacement.leaf()) {
        let fraction = fraction_of(&existing_raw);
        let round = re!("[1-9]").find(fraction).is_none();
        let has_exponent = existing_raw.contains(['e', 'E']);
        let integral = value.fract() == 0.0 && !(value == 0.0 && value.is_sign_negative());
        let decimals = fraction_of(&replacement.raw()).len() as i64;
        // `inf`, `nan` and `-0` have no exponent form.
        let raw = if has_exponent && value.is_finite() && !(value == 0.0 && value.is_sign_negative()) {
            let minimum = if integral && round { decimals.max(fraction.len() as i64) } else { decimals };
            Some(render_exponent_notation(value, minimum, existing_raw.contains('E'))?)
        } else if integral && round {
            Some(to_fixed(value, decimals.max(fraction.len() as i64))?)
        } else {
            None
        };
        if let Some(raw) = raw {
            replacement.set_ty(NodeType::Float);
            set_raw_and_end(replacement, &raw);
        }
    }

    // The trailing comma, or its absence. An added one needs a column before the closing bracket.
    if existing.is_inline() && existing.ty() == replacement.ty() {
        let had = existing.last_item().is_some_and(|last| last.comma.get());
        if let Some(last) = replacement.last_item().filter(|last| last.comma.get() != had) {
            last.comma.set(had);
            if had {
                replacement.lm().end.column += 1;
            }
        }
    }
    Ok(())
}

/// The start of the year 2, in ms.
const YEAR_2: f64 = -62_104_060_800_000.0;
