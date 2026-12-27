//! The few JavaScript string/number primitives the port leans on.
use rt_core::{Error, Result};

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

/// `\s` and what `trim()` strips.
pub(crate) fn is_ws(c: char) -> bool {
    matches!(c, '\t'..='\r' | ' ' | '\u{a0}' | '\u{1680}' | '\u{2000}'..='\u{200a}' | '\u{2028}' | '\u{2029}' | '\u{202f}' | '\u{205f}' | '\u{3000}' | '\u{feff}')
}

pub(crate) fn trim(s: &str) -> &str {
    s.trim_matches(is_ws)
}
pub(crate) fn trim_start(s: &str) -> &str {
    s.trim_start_matches(is_ws)
}
pub(crate) fn trim_end(s: &str) -> &str {
    s.trim_end_matches(is_ws)
}

/// `/^[\w-]+$/`: the key segments written without quotes.
pub(crate) fn is_bare_key(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// `String(number)`.
pub(crate) fn number_to_string(n: f64) -> String {
    ryu_js::Buffer::new().format(n).to_owned()
}

/// `number.toFixed(digits)`.
pub(crate) fn to_fixed(n: f64, digits: i64) -> Result<String> {
    if !(0..=100).contains(&digits) {
        return Err(Error::range_error("toFixed() digits argument must be between 0 and 100"));
    }
    if !n.is_finite() || n.abs() >= 1e21 {
        return Ok(number_to_string(n));
    }
    Ok(ryu_js::Buffer::new().format_to_fixed(n, digits as u8).to_owned())
}

/// `number.toExponential()` of a finite number, split at the `e`: mantissa and signed exponent.
pub(crate) fn to_exponential(n: f64) -> (String, i64) {
    let text = format!("{n:e}");
    let (mantissa, exponent) = text.split_once('e').unwrap_or((&text, "0"));
    (mantissa.to_owned(), exponent.parse().unwrap_or(0))
}

/// `JSON.stringify(string)`.
pub(crate) fn quote_json(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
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
