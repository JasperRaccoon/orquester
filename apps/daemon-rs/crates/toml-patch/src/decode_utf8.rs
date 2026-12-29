//! Port of `decode-utf8.ts`: the byte order mark.
pub(crate) const UTF8_BOM: char = '\u{feff}';

pub(crate) fn has_leading_bom(value: &str) -> bool {
    value.starts_with(UTF8_BOM)
}
pub(crate) fn strip_leading_bom(value: &str) -> &str {
    value.strip_prefix(UTF8_BOM).unwrap_or(value)
}
