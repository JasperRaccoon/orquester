//! JS string operations on UTF-16 units with JS's out-of-range behaviour.

pub(crate) fn encode(text: &str) -> Vec<u16> {
    text.encode_utf16().collect()
}

/// Half of a surrogate pair becomes U+FFFD, as when Node writes such a string out as UTF-8.
pub(crate) fn decode(units: &[u16]) -> String {
    String::from_utf16_lossy(units)
}

/// `text.substring(start, end)`: bounds are clamped, and swapped when reversed.
pub(crate) fn substring(text: &[u16], start: i64, end: i64) -> &[u16] {
    let clamp = |n: i64| n.clamp(0, text.len() as i64) as usize;
    let (a, b) = (clamp(start), clamp(end));
    text.get(a.min(b)..a.max(b)).unwrap_or(&[])
}

/// `text.charCodeAt(offset)`; `None` is `NaN`.
pub(crate) fn char_code_at(text: &[u16], offset: i64) -> Option<u16> {
    text.get(usize::try_from(offset).ok()?).copied()
}
