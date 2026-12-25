//! Port of `literal-string.ts`: whether a value can be written verbatim into a TOML literal string.

/// No apostrophe, no newline, and no control character other than tab.
pub(crate) fn can_use_literal_string(value: &str) -> bool {
    value.bytes().all(|b| b != b'\'' && b != 0x7f && (b >= 0x20 || b == b'\t'))
}

/// No `'''`, no control characters other than tab, and no standalone carriage return.
pub(crate) fn can_use_multiline_literal(value: &str) -> bool {
    let bytes = value.as_bytes();
    !value.contains("'''")
        && bytes.iter().enumerate().all(|(i, b)| match b {
            b'\r' => bytes.get(i + 1) == Some(&b'\n'),
            b'\t' | b'\n' => true,
            b => *b >= 0x20 && *b != 0x7f,
        })
}
