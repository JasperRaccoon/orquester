//! `parse`, `parseDocument`, `stringify`.
use crate::compose::compose;
use crate::document::Document;
use crate::errors::{LineCounter, YAMLError, emit_warning, prettify_error};
use crate::options::{LogLevel, Options};
use crate::parser;
use crate::value::Value;
use rt_core::Result;

/// `parseDocument(source, options)`: one document, with its comments and styles, for reading its errors.
/// `Err` only for bad options, what is wrong with the source is in `errors`.
pub fn parse_document(source: &str, options: &Options) -> Result<Document> {
    let src: Vec<u16> = source.encode_utf16().collect();
    let (tokens, line_starts) = parser::parse(&src);
    let mut docs = compose(tokens, options, src.len() as i64)?;
    let second = docs.get(1).map(|d| d.range.map_or([0, 1], |r| [r[0], r[1]]));
    let mut doc = docs.swap_remove(0);
    if let Some(pos) = second
        && options.log_level != LogLevel::Silent
    {
        let message = "Source contains multiple documents; please use YAML.parseAllDocuments()".into();
        doc.errors.push(YAMLError { name: "YAMLParseError", code: "MULTIPLE_DOCS", message, pos, line_pos: None });
    }
    if options.pretty_errors {
        let lc = LineCounter { line_starts };
        for error in doc.errors.iter_mut().chain(&mut doc.warnings) {
            prettify_error(&src, &lc, error);
        }
    }
    Ok(doc)
}
/// `parse(source, options)`: the value of a single document. Fails with its first [`YAMLError`].
pub fn parse(source: &str, options: &Options) -> Result<Value> {
    let mut doc = parse_document(source, options)?;
    if matches!(options.log_level, LogLevel::Warn | LogLevel::Debug) {
        for w in &doc.warnings {
            emit_warning(&format!("[{}] {w}", w.code));
        }
    }
    if options.log_level != LogLevel::Silent && !doc.errors.is_empty() {
        return Err(doc.errors.swap_remove(0).into());
    }
    doc.to_js()
}
/// [`parse`] to a `serde_json::Value`, see [`Value::to_json`].
pub fn parse_json(source: &str, options: &Options) -> Result<serde_json::Value> {
    Ok(parse(source, options)?.to_json())
}
/// `stringify(value, options)`: the YAML text, ending in a newline. Takes a [`Value`] or a `serde_json::Value`, by value or reference.
/// `undefined` gives an empty string (`undefined` in JS).
pub fn stringify(value: impl Into<Value>, options: &Options) -> Result<String> {
    let value = value.into();
    if value.is_undefined() {
        return Ok(String::new());
    }
    Document::new(value, options)?.to_string_with(options)
}
