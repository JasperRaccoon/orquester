//! Port of `parse-error.ts`.
use crate::location::{Position, find_lines, get_line};
use rt_core::{Error, ErrorClass};
use serde_json::{Map, Value};
use std::borrow::Cow;

/// The thrown syntax error: the message quotes the line and points at the column.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParseError {
    /// With the position, the line and a caret below the column.
    pub message: String,
    /// 1-based.
    pub line: i64,
    /// 0-based (the message prints it 1-based).
    pub column: i64,
}

impl ParseError {
    pub(crate) fn new(input: &[u16], position: Position, message: impl AsRef<str>) -> Self {
        let mut text = format!("Error parsing TOML ({}, {}):\n", position.line, position.column + 1);
        if !input.is_empty() {
            let lines = find_lines(input);
            let line = String::from_utf16_lossy(get_line(input, &lines, position));
            if !line.is_empty() {
                text.push_str(&format!("{line}\n{}^\n", " ".repeat(position.column.max(0) as usize)));
            }
        }
        text.push_str(message.as_ref());
        Self { message: text, line: position.line, column: position.column }
    }
}

impl ErrorClass for ParseError {
    fn name(&self) -> Cow<'static, str> {
        "Error".into()
    }
    fn message(&self) -> String {
        self.message.clone()
    }
    fn props(&self) -> Map<String, Value> {
        let mut m = Map::new();
        m.insert("line".into(), self.line.into());
        m.insert("column".into(), self.column.into());
        m
    }
    fn class_name(&self) -> Cow<'static, str> {
        "ParseError".into()
    }
}

/// A parser error's text without the line it quotes, which can hold a secret (an MCP server's env value).
pub fn error_text(error: &Error) -> String {
    let at = error.message().strip_prefix("Error parsing TOML (").and_then(|rest| rest.split_once("):\n")?.0.split_once(", "));
    at.map_or_else(|| "Not valid TOML.".to_owned(), |(line, column)| format!("Not valid TOML (line {line}, column {column})."))
}

pub(crate) fn err<T>(input: &[u16], position: Position, message: impl AsRef<str>) -> rt_core::Result<T> {
    Err(Error::from(ParseError::new(input, position, message)))
}
