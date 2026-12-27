//! JavaScript string operations. Every index, length and limit counts UTF-16 units, as in JS.
//! What JS and Rust do alike is not here: `includes` = `contains`, `startsWith`, `endsWith`, `repeat`,
//! `toLowerCase` = `to_lowercase`, `toUpperCase` = `to_uppercase`, `[...s]` = `chars()`, `Buffer.byteLength` = `len()`.
use std::borrow::Cow;
use std::cmp::Ordering;
use unicode_normalization::UnicodeNormalization;

const LONE: &str = "\u{FFFD}";

/// `s.length`.
pub fn len(s: &str) -> usize {
    if s.is_ascii() { s.len() } else { s.bytes().map(width).sum() }
}

/// The units a UTF-8 byte adds: 1 for a lead byte, 2 for a four-byte lead, 0 for a continuation.
#[inline]
fn width(b: u8) -> usize {
    ((b & 0xC0) != 0x80) as usize + (b >= 0xF0) as usize
}

/// Where unit `index` falls: its byte offset, and whether it is the second half of the character there.
fn locate(s: &str, index: usize) -> (usize, bool) {
    let mut units = 0;
    for (at, b) in s.bytes().enumerate() {
        let w = width(b);
        if w > 0 {
            if units == index {
                return (at, false);
            }
            if w == 2 && units + 1 == index {
                return (at, true);
            }
            units += w;
        }
    }
    (s.len(), false)
}

/// The byte offset of unit `index` (of the character holding it, when `index` splits a pair; `s.len()` past the end).
pub fn byte_index(s: &str, index: usize) -> usize {
    if s.is_ascii() { index.min(s.len()) } else { locate(s, index).0 }
}
/// The unit index of byte offset `byte` (rounded down to a character boundary).
pub fn unit_index(s: &str, byte: usize) -> usize {
    let mut byte = byte.min(s.len());
    while !s.is_char_boundary(byte) {
        byte -= 1;
    }
    len(&s[..byte])
}

/// The units `from..to`; both in range and ordered.
fn cut(s: &str, from: usize, to: usize) -> Cow<'_, str> {
    if from >= to {
        return Cow::Borrowed("");
    }
    if s.is_ascii() {
        return Cow::Borrowed(&s[from.min(s.len())..to.min(s.len())]);
    }
    let (a, a_half) = locate(s, from);
    let (b, b_half) = locate(&s[a..], to - from + a_half as usize);
    let b = a + b;
    if !a_half && !b_half {
        return Cow::Borrowed(&s[a..b]);
    }
    let mut out = String::with_capacity(b - a + 6);
    let mut start = a;
    if a_half {
        out.push_str(LONE);
        start = a + 4;
    }
    if start <= b {
        out.push_str(&s[start..b]);
        if b_half {
            out.push_str(LONE);
        }
    }
    Cow::Owned(out)
}

fn relative(index: i64, len: usize) -> usize {
    if index < 0 { len.saturating_sub(index.unsigned_abs() as usize) } else { (index as usize).min(len) }
}

/// `s.slice(start, end)`; negative positions count from the end.
pub fn slice(s: &str, start: i64, end: i64) -> Cow<'_, str> {
    if start >= 0 && end >= 0 {
        return cut(s, start as usize, end as usize);
    }
    let n = len(s);
    cut(s, relative(start, n), relative(end, n))
}
/// `s.slice(start)`.
pub fn slice_from(s: &str, start: i64) -> Cow<'_, str> {
    if start < 0 && s.len() as u64 <= start.unsigned_abs() {
        return Cow::Borrowed(s);
    }
    let n = len(s);
    cut(s, relative(start, n), n)
}
/// `s.substring(start, end)`: negatives are 0, and swapped bounds are put in order.
pub fn substring(s: &str, start: i64, end: i64) -> Cow<'_, str> {
    let (a, b) = (start.max(0) as usize, end.max(0) as usize);
    cut(s, a.min(b), a.max(b))
}
/// `s.substring(start)`.
pub fn substring_from(s: &str, start: i64) -> Cow<'_, str> {
    cut(s, start.max(0) as usize, len(s))
}
/// `s.substr(start, length)`.
pub fn substr(s: &str, start: i64, length: i64) -> Cow<'_, str> {
    let n = len(s);
    let from = relative(start, n);
    cut(s, from, from.saturating_add(length.max(0) as usize).min(n))
}

/// `s.at(index)`: `None` is `undefined`.
pub fn at(s: &str, index: i64) -> Option<String> {
    let n = len(s);
    let i = if index < 0 { n.checked_sub(index.unsigned_abs() as usize)? } else { index as usize };
    (i < n).then(|| cut(s, i, i + 1).into_owned())
}
/// `s.charAt(index)` and `s[index] ?? ""`.
pub fn char_at(s: &str, index: i64) -> String {
    if index < 0 { String::new() } else { at(s, index).unwrap_or_default() }
}
/// `s.charCodeAt(index)`, true halves of a pair included; `None` is `NaN`.
pub fn char_code_at(s: &str, index: usize) -> Option<u16> {
    if s.is_ascii() {
        return s.as_bytes().get(index).map(|b| *b as u16);
    }
    let (byte, half) = locate(s, index);
    let c = s[byte..].chars().next()?;
    Some(c.encode_utf16(&mut [0; 2])[half as usize])
}
/// `s.codePointAt(index)`: at the second half of a pair, that half.
pub fn code_point_at(s: &str, index: usize) -> Option<u32> {
    let (byte, half) = locate(s, index);
    let c = s[byte..].chars().next()?;
    Some(if half { c.encode_utf16(&mut [0; 2])[1] as u32 } else { c as u32 })
}
/// `String.fromCharCode(...units)`.
pub fn from_char_code(units: &[u16]) -> String {
    String::from_utf16_lossy(units)
}
/// `String.fromCodePoint(point)`; `None` where JS throws a RangeError. A surrogate is U+FFFD.
pub fn from_code_point(point: u32) -> Option<String> {
    (point <= 0x10FFFF).then(|| char::from_u32(point).unwrap_or('\u{FFFD}').into())
}
/// The string as UTF-16 units, for code that walks `charCodeAt`.
pub fn units(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}
/// The string of these units; lone surrogates become U+FFFD.
pub fn from_units(units: &[u16]) -> String {
    String::from_utf16_lossy(units)
}

/// `s.indexOf(needle)`; `None` is -1.
pub fn index_of(s: &str, needle: &str) -> Option<usize> {
    s.find(needle).map(|b| unit_index(s, b))
}
/// `s.indexOf(needle, from)`.
pub fn index_of_from(s: &str, needle: &str, from: usize) -> Option<usize> {
    let n = len(s);
    let from = from.min(n);
    if needle.is_empty() {
        return Some(from);
    }
    let (mut byte, half) = locate(s, from);
    let mut base = from;
    if half {
        byte += 4;
        base += 1;
    }
    s[byte..].find(needle).map(|b| base + len(&s[byte..byte + b]))
}
/// `s.lastIndexOf(needle)`.
pub fn last_index_of(s: &str, needle: &str) -> Option<usize> {
    s.rfind(needle).map(|b| unit_index(s, b))
}
/// `s.lastIndexOf(needle, from)`: the last match starting at or before `from`.
pub fn last_index_of_from(s: &str, needle: &str, from: usize) -> Option<usize> {
    if needle.is_empty() {
        return Some(from.min(len(s)));
    }
    let mut end = byte_index(s, from).saturating_add(needle.len()).min(s.len());
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    s[..end].rfind(needle).map(|b| unit_index(s, b))
}
/// `s.startsWith(needle, position)`.
pub fn starts_with_at(s: &str, needle: &str, position: usize) -> bool {
    let (byte, half) = if s.is_ascii() { (position.min(s.len()), false) } else { locate(s, position) };
    needle.is_empty() || (!half && s[byte..].starts_with(needle))
}

/// `s.split(separator)`. `""` splits into units, a cut pair giving two U+FFFD.
pub fn split<'a>(s: &'a str, separator: &str) -> Vec<&'a str> {
    if !separator.is_empty() {
        return s.split(separator).collect();
    }
    let mut out = Vec::with_capacity(s.len());
    for (i, c) in s.char_indices() {
        if c.len_utf16() == 2 {
            out.extend([LONE, LONE]);
        } else {
            out.push(&s[i..i + c.len_utf8()]);
        }
    }
    out
}
/// `s.split(separator, limit)`: the first `limit` pieces, the rest dropped (unlike `splitn`).
pub fn split_limit<'a>(s: &'a str, separator: &str, limit: usize) -> Vec<&'a str> {
    if separator.is_empty() {
        let mut all = split(s, separator);
        all.truncate(limit);
        return all;
    }
    s.split(separator).take(limit).collect()
}

/// What `trim` and `\s` call whitespace: Unicode's, with U+FEFF and without U+0085.
pub fn is_whitespace(c: char) -> bool {
    matches!(
        c,
        '\t'..='\r' | ' ' | '\u{A0}' | '\u{1680}' | '\u{2000}'..='\u{200A}' | '\u{2028}' | '\u{2029}' | '\u{202F}' | '\u{205F}' | '\u{3000}' | '\u{FEFF}'
    )
}
/// `s.trim()`.
pub fn trim(s: &str) -> &str {
    s.trim_matches(is_whitespace)
}
/// `s.trimStart()`.
pub fn trim_start(s: &str) -> &str {
    s.trim_start_matches(is_whitespace)
}
/// `s.trimEnd()`.
pub fn trim_end(s: &str) -> &str {
    s.trim_end_matches(is_whitespace)
}

fn padding(s: &str, target: usize, fill: &str) -> String {
    let missing = target.saturating_sub(len(s));
    let unit = len(fill);
    if missing == 0 || unit == 0 {
        return String::new();
    }
    let mut out = fill.repeat(missing / unit);
    out.push_str(&cut(fill, 0, missing % unit));
    out
}
/// `s.padStart(target, fill)`.
pub fn pad_start(s: &str, target: usize, fill: &str) -> String {
    padding(s, target, fill) + s
}
/// `s.padEnd(target, fill)`.
pub fn pad_end(s: &str, target: usize, fill: &str) -> String {
    format!("{s}{}", padding(s, target, fill))
}

/// `a < b`, `a > b` and the default `.sort()` order: by UTF-16 unit, not by code point.
pub fn compare(a: &str, b: &str) -> Ordering {
    let (x, y) = (a.as_bytes(), b.as_bytes());
    match x.iter().zip(y).position(|(p, q)| p != q) {
        None => x.len().cmp(&y.len()),
        Some(i) => {
            // Only U+E000..U+FFFF against an astral character sorts differently from UTF-8.
            let (p, q) = (x[i], y[i]);
            match (p >= 0xF0, q >= 0xF0) {
                (true, false) if q >= 0xEE => Ordering::Less,
                (false, true) if p >= 0xEE => Ordering::Greater,
                _ => p.cmp(&q),
            }
        }
    }
}

/// `s.replace(search, replacement)` with a string `search`: the first match; `$$ $& $` $'` expand in `replacement`.
/// For a replacement TS computes in a function, use `str::replacen(search, value, 1)`.
pub fn replace(s: &str, search: &str, replacement: &str) -> String {
    match s.find(search) {
        None => s.to_owned(),
        Some(at) => {
            let mut out = String::with_capacity(s.len() + replacement.len());
            out.push_str(&s[..at]);
            expand_into(&mut out, replacement, s, at, at + search.len());
            out.push_str(&s[at + search.len()..]);
            out
        }
    }
}
/// `s.replaceAll(search, replacement)` with a string `search`; same expansion.
/// For a replacement TS computes in a function, or one with no `$`, `str::replace` does the same.
pub fn replace_all(s: &str, search: &str, replacement: &str) -> String {
    if !replacement.contains('$') && !search.is_empty() {
        return s.replace(search, replacement);
    }
    if search.is_empty() {
        // Between every two units, the halves of a pair included.
        let u = units(s);
        let mut out = Vec::with_capacity(u.len() * 2);
        for i in 0..=u.len() {
            expand(replacement, |part| match part {
                Part::Text(t) => out.extend(t.encode_utf16()),
                Part::Match => {}
                Part::Before => out.extend(&u[..i]),
                Part::After => out.extend(&u[i..]),
            });
            out.extend(u.get(i));
        }
        return from_units(&out);
    }
    let mut out = String::with_capacity(s.len());
    let mut last = 0;
    for (at, found) in s.match_indices(search) {
        out.push_str(&s[last..at]);
        expand_into(&mut out, replacement, s, at, at + found.len());
        last = at + found.len();
    }
    out.push_str(&s[last..]);
    out
}
enum Part<'a> {
    Text(&'a str),
    Match,
    Before,
    After,
}
/// The pieces `$` stands for in a replacement, in order.
fn expand(replacement: &str, mut put: impl FnMut(Part<'_>)) {
    let mut rest = replacement;
    while let Some(i) = rest.find('$') {
        put(Part::Text(&rest[..i]));
        let (part, used) = match rest.as_bytes().get(i + 1) {
            Some(b'$') => (Part::Text("$"), 2),
            Some(b'&') => (Part::Match, 2),
            Some(b'`') => (Part::Before, 2),
            Some(b'\'') => (Part::After, 2),
            _ => (Part::Text("$"), 1),
        };
        put(part);
        rest = &rest[i + used..];
    }
    put(Part::Text(rest));
}
fn expand_into(out: &mut String, replacement: &str, s: &str, start: usize, end: usize) {
    expand(replacement, |part| {
        out.push_str(match part {
            Part::Text(t) => t,
            Part::Match => &s[start..end],
            Part::Before => &s[..start],
            Part::After => &s[end..],
        });
    });
}

/// `s.normalize("NFC")` and `s.normalize()`.
pub fn nfc(s: &str) -> String {
    if s.is_ascii() { s.to_owned() } else { s.nfc().collect() }
}
/// `s.normalize("NFD")`.
pub fn nfd(s: &str) -> String {
    s.nfd().collect()
}
/// `s.normalize("NFKC")`.
pub fn nfkc(s: &str) -> String {
    s.nfkc().collect()
}
/// `s.normalize("NFKD")`.
pub fn nfkd(s: &str) -> String {
    s.nfkd().collect()
}
