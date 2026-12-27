//! Literal port of `jsonc-parser` 3.3.1 (MIT, Microsoft; see `LICENSE.md`): parse, edit and format JSON with comments.
//!
//! - Every `offset`, `length` and column counts UTF-16 units, as in JS: slice the text with `rt::str16`, never with `&text[a..b]`.
//!   They are `i64`; an [`Edit`] of a malformed document can have a negative length, and [`apply_edits`] applies it as JS does.
//! - `undefined` is `None`: no value parsed, no node found, "remove this" for [`modify`].
//! - Parsed values are `serde_json::Value` as JS would hold them: `1.0` and `1e0` are the integer `1`, integers beyond 2^53 are
//!   rounded doubles, integer-like object keys come first in ascending order, a repeated key keeps its first place and last value.
//!   What a `Value` cannot hold: `1e999` (`Infinity`) is `Null`, which is how JS serialises it, and a lone surrogate escape is U+FFFD.
//! - Functions that walk a document return `rt::Result` only because nesting past [`MAX_DEPTH`] throws the
//!   `RangeError: Maximum call stack size exceeded` it throws in Node. Syntax errors never fail: they go to `errors`.
#![allow(clippy::type_complexity)]

mod edit;
mod format;
mod json;
mod parser;
mod scanner;
mod text;

#[cfg(test)]
#[path = "oracle_test.rs"]
mod oracle_test;

pub use edit::{ModificationOptions, modify};
pub use format::{FormattingOptions, format};
pub use parser::{
    JSONPath, JSONVisitor, Location, MAX_DEPTH, Node, NodeType, ParseError, ParseOptions, PathSupplier, Segment, find_node_at_location,
    find_node_at_offset, get_location, get_node_path, get_node_value, parse, parse_tree, strip_comments, visit,
};
pub use scanner::{JSONScanner, ScanError, SyntaxKind, create_scanner};

use rt_core::{Error, Result};

/// What was wrong at a [`ParseError`]; `code as i32` is the TS enum's number.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(i32)]
pub enum ParseErrorCode {
    InvalidSymbol = 1,
    InvalidNumberFormat = 2,
    PropertyNameExpected = 3,
    ValueExpected = 4,
    ColonExpected = 5,
    CommaExpected = 6,
    CloseBraceExpected = 7,
    CloseBracketExpected = 8,
    EndOfFileExpected = 9,
    InvalidCommentToken = 10,
    UnexpectedEndOfComment = 11,
    UnexpectedEndOfString = 12,
    UnexpectedEndOfNumber = 13,
    InvalidUnicode = 14,
    InvalidEscapeCharacter = 15,
    InvalidCharacter = 16,
}

/// The code's name (`"ValueExpected"`), as it goes in user-visible messages.
pub fn print_parse_error_code(code: ParseErrorCode) -> &'static str {
    match code {
        ParseErrorCode::InvalidSymbol => "InvalidSymbol",
        ParseErrorCode::InvalidNumberFormat => "InvalidNumberFormat",
        ParseErrorCode::PropertyNameExpected => "PropertyNameExpected",
        ParseErrorCode::ValueExpected => "ValueExpected",
        ParseErrorCode::ColonExpected => "ColonExpected",
        ParseErrorCode::CommaExpected => "CommaExpected",
        ParseErrorCode::CloseBraceExpected => "CloseBraceExpected",
        ParseErrorCode::CloseBracketExpected => "CloseBracketExpected",
        ParseErrorCode::EndOfFileExpected => "EndOfFileExpected",
        ParseErrorCode::InvalidCommentToken => "InvalidCommentToken",
        ParseErrorCode::UnexpectedEndOfComment => "UnexpectedEndOfComment",
        ParseErrorCode::UnexpectedEndOfString => "UnexpectedEndOfString",
        ParseErrorCode::UnexpectedEndOfNumber => "UnexpectedEndOfNumber",
        ParseErrorCode::InvalidUnicode => "InvalidUnicode",
        ParseErrorCode::InvalidEscapeCharacter => "InvalidEscapeCharacter",
        ParseErrorCode::InvalidCharacter => "InvalidCharacter",
    }
}

/// A replacement of `length` UTF-16 units at `offset` by `content`; offsets refer to the original text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Edit {
    /// Where the change starts.
    pub offset: i64,
    /// How much is replaced; 0 is an insert.
    pub length: i64,
    /// The new text; empty is a removal.
    pub content: String,
}

/// The edits of one [`format()`] or [`modify`] call; do not concatenate the results of several calls.
pub type EditResult = Vec<Edit>;

/// A range of the text, in UTF-16 units.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Range {
    pub offset: i64,
    pub length: i64,
}

/// The text with `edits` applied, whatever their order; `Err("Overlapping edit")` when two of them overlap.
pub fn apply_edits(text: &str, edits: &[Edit]) -> Result<String> {
    let units = text::encode(text);
    let mut sorted: Vec<&Edit> = edits.iter().collect();
    sorted.sort_by(|a, b| a.offset.cmp(&b.offset).then(a.length.cmp(&b.length)));
    let mut last_modified_offset = units.len() as i64;
    for e in sorted.iter().rev() {
        if e.offset + e.length > last_modified_offset {
            return Err(Error::new("Overlapping edit"));
        }
        last_modified_offset = e.offset;
    }
    Ok(text::decode(&edit::apply_ascending(units, &sorted)))
}
