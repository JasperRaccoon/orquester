//! The lines of a text as Node's `readline` splits them.

/// Ends at `\n`, `\r\n`, `\r`, U+2028 and U+2029; what follows the last one counts when it is not empty.
pub(crate) fn split(text: &str) -> impl Iterator<Item = &str> {
    let mut rest = text;
    std::iter::from_fn(move || {
        if rest.is_empty() {
            return None;
        }
        let Some(at) = rest.find(['\n', '\r', '\u{2028}', '\u{2029}']) else {
            return Some(std::mem::take(&mut rest));
        };
        let (line, end) = rest.split_at(at);
        let width = if end.starts_with("\r\n") { 2 } else { end.chars().next().map_or(0, char::len_utf8) };
        rest = &end[width..];
        Some(line)
    })
}
