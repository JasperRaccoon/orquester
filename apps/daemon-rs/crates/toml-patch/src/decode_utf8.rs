//! Port of `decode-utf8.ts`: strict UTF-8 decoding and the byte order mark.
use rt_core::{Error, Result};

pub(crate) const UTF8_BOM: char = '\u{feff}';

/// Decodes UTF-8 bytes in fatal mode, keeping any leading BOM.
pub(crate) fn decode_utf8_bytes(value: &[u8]) -> Result<&str> {
    std::str::from_utf8(value).map_err(|_| {
        Error::type_error("The encoded data was not valid for encoding utf-8")
            .with_code("ERR_ENCODING_INVALID_ENCODED_DATA")
    })
}
pub(crate) fn has_leading_bom(value: &str) -> bool {
    value.starts_with(UTF8_BOM)
}
pub(crate) fn strip_leading_bom(value: &str) -> &str {
    value.strip_prefix(UTF8_BOM).unwrap_or(value)
}
