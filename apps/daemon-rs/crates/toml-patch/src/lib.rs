//! toml-patch
mod cst;
mod cst_source;
mod date_format;
mod decode_utf8;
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
mod to_js;
mod to_toml;
mod tokenizer;
mod toml_format;
mod truncate;
mod utils;
mod value;
mod writer;
pub use cst::{Node, NodeType};
pub use date_format::{DateKind, TomlDate};
pub use location::{Location, Position};
pub use parse_error::ParseError;
pub use to_js::{IntegersAsBigInt, ParseOptions};
pub use toml_format::{FormatArg, MultilineContainerMode, NewLine, PartialTomlFormat, TomlFormat};
pub use value::{BigInt, ToTomlTable, TomlTable, TomlValue};

use decode_utf8::{UTF8_BOM, decode_utf8_bytes, strip_leading_bom};
use parse_toml::Blocks;
use rt_core::Result;

pub fn parse(toml: impl AsRef<str>) -> Result<TomlTable> {
    parse_with(toml, ParseOptions::default())
}
pub fn parse_with(toml: impl AsRef<str>, options: ParseOptions) -> Result<TomlTable> {
    let input: Vec<u16> = strip_leading_bom(toml.as_ref()).encode_utf16().collect();
    to_js::to_js(Blocks::new(&input), &input, options)
}
pub fn parse_bytes(toml: &[u8], options: ParseOptions) -> Result<TomlTable> {
    parse_with(decode_utf8_bytes(toml)?, options)
}
pub fn stringify(value: &(impl ToTomlTable + ?Sized)) -> Result<String> {
    stringify_with(value, TomlFormat::default())
}
pub fn stringify_with(value: &(impl ToTomlTable + ?Sized), format: impl Into<FormatArg>) -> Result<String> {
    let format = format.into().resolve(TomlFormat::default);
    let document = parse_js::parse_js(&*value.to_toml_table()?, &format)?;
    let default = TomlFormat { escape_sequence_upper_case: format.escape_sequence_upper_case, ..Default::default() };
    let items = document.items();
    let toml =
        if format == default { to_toml::to_toml_sequential(&items, &format)? } else { to_toml::to_toml(&items, &format)? };
    Ok(if format.leading_bom { format!("{UTF8_BOM}{toml}") } else { toml })
}
