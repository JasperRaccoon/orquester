//! Port of `@decimalturn/toml-patch` 3.3.0 (MIT, see LICENSE): TOML text to values ([`parse`]), values to text
//! ([`stringify`]) and edits that keep a document's formatting, comments and order ([`patch`]).
//!
//! ```
//! let text = "# mine\nname = 'x' # keep\n\n[server]\nport = 80\n";
//! let mut config = toml_patch::parse(text)?;
//! config.get_mut("server").and_then(|s| s.as_table_mut()).unwrap().insert("port", 8080);
//! assert_eq!(toml_patch::patch(text, &config)?, "# mine\nname = 'x' # keep\n\n[server]\nport = 8080\n");
//! # Ok::<(), rt_core::Error>(())
//! ```
//!
//! Values are [`TomlValue`]s: what JS holds, as data. `serde_json` values go in wherever a table is taken
//! ([`ToTomlTable`]) and come out with `to_json`. Errors are `rt_core::Error`s with the package's names and messages;
//! a syntax error is an `Error` whose message starts with `Error parsing TOML (line, column):`, see [`ParseError`].
//!
//! Where it differs: more than 256 nested inline containers or 1000 key segments fail with JS's
//! `RangeError: Maximum call stack size exceeded`, which Node reaches later.
mod comment_alignment;
mod comment_ownership;
mod cst;
mod cst_source;
mod date_format;
mod decode_utf8;
mod diff;
mod escape_preference;
mod find_by_path;
mod formatter;
mod generate;
mod inline_format;
mod inline_layout;
mod js;
mod line_ending_backslash;
mod literal_string;
mod location;
mod parse_error;
mod parse_js;
mod parse_string;
mod parse_toml;
mod patch;
mod to_js;
mod to_toml;
mod tokenizer;
mod toml_document;
mod toml_format;
mod truncate;
mod update_order;
mod utils;
mod value;
mod writer;
pub use cst::{Node, NodeType};
pub use date_format::{DateKind, TomlDate};
pub use location::{Location, Position};
pub use parse_error::ParseError;
pub use to_js::{IntegersAsBigInt, ParseOptions};
pub use toml_document::TomlDocument;
pub use toml_format::{FormatArg, MultilineContainerMode, NewLine, PartialTomlFormat, TomlFormat};
pub use value::{BigInt, ToTomlTable, TomlTable, TomlValue};

use decode_utf8::{UTF8_BOM, decode_utf8_bytes, strip_leading_bom};
use parse_toml::Blocks;
use rt_core::Result;

/// `parse(text)`: the document's value. A leading U+FEFF is skipped.
pub fn parse(toml: impl AsRef<str>) -> Result<TomlTable> {
    parse_with(toml, ParseOptions::default())
}
/// `parse(text, options)`.
pub fn parse_with(toml: impl AsRef<str>, options: ParseOptions) -> Result<TomlTable> {
    let input: Vec<u16> = strip_leading_bom(toml.as_ref()).encode_utf16().collect();
    to_js::to_js(Blocks::new(&input), &input, options)
}
/// `parse(bytes, options)`: UTF-8, a `TypeError` when it is not.
pub fn parse_bytes(toml: &[u8], options: ParseOptions) -> Result<TomlTable> {
    parse_with(decode_utf8_bytes(toml)?, options)
}
/// `stringify(value)`.
pub fn stringify(value: &(impl ToTomlTable + ?Sized)) -> Result<String> {
    stringify_with(value, TomlFormat::default())
}
/// `stringify(value, format)`: a whole [`TomlFormat`] or some options over the defaults ([`PartialTomlFormat`]).
pub fn stringify_with(value: &(impl ToTomlTable + ?Sized), format: impl Into<FormatArg>) -> Result<String> {
    let format = format.into().resolve(TomlFormat::default);
    let document = parse_js::parse_js(&*value.to_toml_table()?, &format)?;
    let default = TomlFormat { escape_sequence_upper_case: format.escape_sequence_upper_case, ..Default::default() };
    let items = document.items();
    let toml = if format == default {
        to_toml::to_toml_sequential(&items, &format)?
    } else {
        to_toml::to_toml(&items, &format)?
    };
    Ok(if format.leading_bom { format!("{UTF8_BOM}{toml}") } else { toml })
}

/// `patch(existing, updated)`: the text `existing` edited to hold exactly `updated`, all else kept as it was written.
pub fn patch(existing: &str, updated: &(impl ToTomlTable + ?Sized)) -> Result<String> {
    patch_with(existing, updated, PartialTomlFormat::default())
}
/// `patch(existing, updated, format)`: options left out are detected in `existing`. They shape what is new.
pub fn patch_with(
    existing: &str,
    updated: &(impl ToTomlTable + ?Sized),
    format: impl Into<FormatArg>,
) -> Result<String> {
    patch::patch_text(existing, &*updated.to_toml_table()?, format.into())
}
/// `parseDocument(text)`; [`TomlDocument::with_options`] takes options.
pub fn parse_document(toml: impl AsRef<str>) -> Result<TomlDocument> {
    TomlDocument::new(toml)
}

#[cfg(test)]
extern crate self as toml_patch;
#[cfg(test)]
#[path = "../tests/common/mod.rs"]
#[allow(dead_code)]
mod common;

/// The results are checked in tests/golden.rs, which cannot see what is printed.
#[cfg(test)]
#[test]
fn warnings() {
    let mut warned = 0;
    for file in ["suite-patch", "corpus-patch", "daemon-edits"] {
        for vector in common::vectors(&format!("{}/tests/golden/{file}.json", env!("CARGO_MANIFEST_DIR"))) {
            js::WARNINGS.take();
            // Its result is not the matter here.
            let _ = common::run(&vector["call"]);
            let expected = vector.get("warnings").cloned().unwrap_or_else(|| serde_json::json!([]));
            assert_eq!(serde_json::json!(js::WARNINGS.take()), expected, "{}", vector["call"]);
            warned += usize::from(expected != serde_json::json!([]));
        }
    }
    assert!(warned > 10);
}
