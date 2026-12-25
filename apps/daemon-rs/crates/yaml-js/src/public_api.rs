//! `parse`, `parseDocument`, `parseAllDocuments`, `stringify`.
use crate::compose::compose;
use crate::document::Document;
use crate::errors::{LineCounter, YAMLError, emit_warning, prettify_error};
use crate::options::{LogLevel, Options};
use crate::parser;
use crate::value::Value;
use rt_core::Result;

fn documents(source: &str, options: &Options, force: bool) -> Result<Vec<Document>> {
    let src: Vec<u16> = source.encode_utf16().collect();
    let (tokens, line_starts) = parser::parse(&src);
    let mut docs = compose(tokens, options, force.then_some(src.len() as i64))?;
    if force && docs.len() > 1 {
        let pos = docs[1].range.map_or([0, 1], |r| [r[0], r[1]]);
        docs.truncate(1);
        if options.log_level != LogLevel::Silent {
            let message = "Source contains multiple documents; please use YAML.parseAllDocuments()".into();
            docs[0].errors.push(YAMLError { name: "YAMLParseError", code: "MULTIPLE_DOCS", message, pos, line_pos: None });
        }
    }
    if options.pretty_errors {
        let lc = LineCounter { line_starts };
        for error in docs.iter_mut().flat_map(|d| d.errors.iter_mut().chain(&mut d.warnings)) {
            prettify_error(&src, &lc, error);
        }
    }
    Ok(docs)
}

/// `parseAllDocuments(source, options)`: the documents of a stream; none for an empty one.
/// `Err` only for bad options, what is wrong with the source is in each document's `errors`.
pub fn parse_all_documents(source: &str, options: &Options) -> Result<Vec<Document>> {
    documents(source, options, false)
}
/// `parseDocument(source, options)`: one document, with its comments and styles, for reading errors or editing.
/// `Err` only for bad options, what is wrong with the source is in `errors`.
pub fn parse_document(source: &str, options: &Options) -> Result<Document> {
    match documents(source, options, true)?.into_iter().next() {
        Some(doc) => Ok(doc),
        None => Document::new(Value::Undefined, options),
    }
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
    doc.to_js_with(options)
}
/// [`parse`] to a `serde_json::Value`, see [`Value::to_json`].
pub fn parse_json(source: &str, options: &Options) -> Result<serde_json::Value> {
    Ok(parse(source, options)?.to_json())
}
/// `stringify(value, options)`: the YAML text, ending in a newline. Takes a [`Value`] or a `serde_json::Value`, by value or reference.
/// `undefined` gives an empty string (`undefined` in JS).
pub fn stringify(value: impl Into<Value>, options: &Options) -> Result<String> {
    let value = value.into();
    if value.is_undefined() && !options.keep_undefined {
        return Ok(String::new());
    }
    Document::new(value, options)?.to_string_with(options)
}
