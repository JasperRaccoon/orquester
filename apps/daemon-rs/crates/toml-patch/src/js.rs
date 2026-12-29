//! The few JavaScript string/number primitives the port leans on.
use rt_core::{Error, Result};
pub(crate) use rt_js::json::quote as quote_json;
pub(crate) use rt_js::num::to_string as number_to_string;
pub(crate) use rt_js::str16::{is_whitespace as is_ws, trim, trim_end, trim_start};

/// `s.length`.
pub(crate) fn len16(s: &str) -> i64 {
    if s.is_ascii() { s.len() as i64 } else { s.encode_utf16().count() as i64 }
}

/// `s.slice(start, end)` for non-negative, in-order UTF-16 offsets.
pub(crate) fn slice16(s: &str, start: i64, end: i64) -> String {
    let (start, end) = (start.max(0) as usize, end.max(0) as usize);
    if s.is_ascii() {
        let end = end.min(s.len());
        return if start < end { s[start..end].to_owned() } else { String::new() };
    }
    let units: Vec<u16> = s.encode_utf16().skip(start).take(end.saturating_sub(start)).collect();
    String::from_utf16_lossy(&units)
}

pub(crate) fn slice16_from(s: &str, start: i64) -> String {
    slice16(s, start, i64::MAX)
}

/// `text.repeat(count)`.
pub(crate) fn repeat(text: &str, count: i64) -> Result<String> {
    if count < 0 {
        return Err(Error::range_error(format!("Invalid count value: {count}")));
    }
    Ok(text.repeat(count as usize))
}

/// `/^[\w-]+$/`: the key segments written without quotes.
pub(crate) fn is_bare_key(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// `number.toFixed(digits)`.
pub(crate) fn to_fixed(n: f64, digits: i64) -> Result<String> {
    if !(0..=100).contains(&digits) {
        return Err(Error::range_error("toFixed() digits argument must be between 0 and 100"));
    }
    Ok(rt_js::num::to_fixed(n, digits as usize))
}

/// `number.toExponential()` of a finite number, split at the `e`: mantissa and signed exponent.
pub(crate) fn to_exponential(n: f64) -> (String, i64) {
    let text = format!("{n:e}");
    let (mantissa, exponent) = text.split_once('e').unwrap_or((&text, "0"));
    (mantissa.to_owned(), exponent.parse().unwrap_or(0))
}

/// `JSON.stringify(array of strings)`: the unambiguous form of a key path.
pub(crate) fn quote_path<S: AsRef<str>>(parts: &[S]) -> String {
    let inner: Vec<String> = parts.iter().map(|p| quote_json(p.as_ref())).collect();
    format!("[{}]", inner.join(","))
}

/// `text.split(/\r\n|\n/)`, which is also `text.split(/\r?\n/)`.
pub(crate) fn split_lines(text: &str) -> Vec<&str> {
    let mut pieces: Vec<&str> = text.split('\n').collect();
    let last = pieces.len() - 1;
    // Every piece but the last was followed by `\n`; one `\r` right before it belongs to the break.
    for piece in &mut pieces[..last] {
        *piece = piece.strip_suffix('\r').unwrap_or(piece);
    }
    pieces
}

/// `console.warn(text)`.
pub(crate) fn warn(text: &str) {
    #[cfg(test)]
    WARNINGS.with_borrow_mut(|w| w.push(text.to_owned()));
    #[cfg(not(test))]
    eprintln!("{text}");
}
#[cfg(test)]
thread_local!(pub(crate) static WARNINGS: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) });
