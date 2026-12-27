//! Port of `parse-string.ts`: decodes the raw text of a key or string.
use crate::js::quote_json;
use rt_core::{Error, Result};

pub(crate) fn parse_string(raw: &str) -> Result<String> {
    // `raw.slice(n, raw.length - n)`; the delimiters are ASCII.
    let inner = |n: usize| raw.get(n..raw.len().saturating_sub(n)).unwrap_or("");
    if raw.starts_with("'''") {
        Ok(trim_leading_newline(inner(3)).to_owned())
    } else if raw.starts_with('\'') {
        Ok(slice_quoted(raw))
    } else if raw.starts_with("\"\"\"") {
        unescape_basic_string(trim_leading_newline(inner(3)), true)
    } else if raw.starts_with('"') {
        unescape_basic_string(&slice_quoted(raw), false)
    } else {
        Ok(raw.to_owned())
    }
}

/// `raw.slice(1, raw.length - 1)`: the last character may be something else than the quote (`"a"b`).
fn slice_quoted(raw: &str) -> String {
    let mut chars = raw.chars();
    chars.next();
    match chars.next_back() {
        // Half of a surrogate pair would remain.
        Some(c) if c.len_utf16() == 2 => format!("{}\u{fffd}", chars.as_str()),
        _ => chars.as_str().to_owned(),
    }
}

/// Reads `count` hex digits after `at`. JS indexes past the end without a check when exactly one digit is missing.
fn hex(units: &[u16], at: usize, count: usize, invalid: impl Fn() -> Error) -> Result<u32> {
    if at + count > units.len() {
        return Err(invalid());
    }
    let mut value = 0;
    for i in at + 1..=at + count {
        let Some(unit) = units.get(i) else {
            return Err(Error::type_error("Cannot read properties of undefined (reading 'charCodeAt')"));
        };
        match char::from_u32(u32::from(*unit)).and_then(|c| c.to_digit(16)) {
            Some(digit) => value = value << 4 | digit,
            None => return Err(invalid()),
        }
    }
    Ok(value)
}

/// Single-pass unescape for basic strings; multiline ones also take line-ending backslashes.
fn unescape_basic_string(value: &str, multiline: bool) -> Result<String> {
    if !value.contains('\\') {
        return Ok(value.to_owned());
    }
    let units: Vec<u16> = value.encode_utf16().collect();
    let len = units.len();
    let text = |from: usize, to: usize| String::from_utf16_lossy(units.get(from.min(len)..to.min(len)).unwrap_or(&[]));
    let mut out: Vec<u16> = Vec::with_capacity(len);
    let push = |out: &mut Vec<u16>, c: char| out.extend_from_slice(c.encode_utf16(&mut [0; 2]));
    let mut i = 0;
    while let Some(&unit) = units.get(i) {
        if unit != u16::from(b'\\') {
            out.push(unit);
            i += 1;
            continue;
        }
        i += 1;
        let Some(&esc) = units.get(i) else {
            return Err(Error::new("Trailing backslash"));
        };
        let invalid_escape = || Error::new(format!("Invalid escape sequence: \\{}", text(i, i + 1)));
        let Some(esc) = u8::try_from(esc).ok() else {
            return Err(invalid_escape());
        };
        match esc {
            b'b' => out.push(8),
            b't' => out.push(9),
            b'n' => out.push(10),
            b'f' => out.push(12),
            b'r' => out.push(13),
            b'"' | b'\\' => out.push(esc.into()),
            b'e' => out.push(0x1b),
            b'u' | b'U' => {
                let count = if esc == b'u' { 4 } else { 8 };
                let digits = || text(i + 1, i + 1 + count);
                let letter = char::from(esc);
                let cp =
                    hex(&units, i, count, || Error::new(format!("Invalid Unicode escape: \\{letter}{}", digits())))?;
                if (0xd800..=0xdfff).contains(&cp) {
                    return Err(Error::new(format!("Invalid \\{letter}{}: surrogates not allowed", digits())));
                }
                match char::from_u32(cp) {
                    Some(c) => push(&mut out, c),
                    None => return Err(Error::range_error(format!("Invalid code point {cp}"))),
                }
                i += count;
            }
            b'x' => {
                let cp = hex(&units, i, 2, || Error::new(format!("Invalid hex escape: \\x{}", text(i + 1, i + 3))))?;
                out.push(cp as u16);
                i += 2;
            }
            // A line-ending backslash needs at least one newline in the whitespace that follows it.
            b'\n' | b'\r' | b' ' | b'\t' if multiline => {
                let mut has_newline = false;
                let mut j = i;
                while let Some(&u) = units.get(j) {
                    match u {
                        0x0a | 0x0d => has_newline = true,
                        0x20 | 0x09 => {}
                        _ => break,
                    }
                    j += 1;
                }
                if !has_newline {
                    return Err(invalid_escape());
                }
                i = j - 1;
            }
            _ => return Err(invalid_escape()),
        }
        i += 1;
    }
    Ok(String::from_utf16_lossy(&out))
}

/// `JSON.stringify(value)` without its quotes.
pub(crate) fn escape(value: &str) -> String {
    let quoted = quote_json(value);
    quoted.get(1..quoted.len() - 1).unwrap_or("").to_owned()
}

fn trim_leading_newline(value: &str) -> &str {
    value.strip_prefix('\n').or_else(|| value.strip_prefix("\r\n")).unwrap_or(value)
}
