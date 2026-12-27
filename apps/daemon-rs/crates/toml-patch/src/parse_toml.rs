//! Port of `parse-toml.ts`: tokens to syntax tree, one top-level block at a time (callers interleave work with the
//! parse, which decides which error of a broken document surfaces first).
use crate::cst::{Leaf, Node, NodeType};
use crate::date_format::{self as dates, TomlDate};
use crate::js::{repeat, trim};
use crate::location::{Location, Position, find_lines, get_line, pos};
use crate::parse_error::err;
use crate::parse_string::parse_string;
use crate::tokenizer::{Cursor, NewlineScanState, Token, TokenType};
use crate::utils::re;
use crate::value::BigInt;
use rt_core::{Error, Result};
use std::collections::VecDeque;

/// Nesting beyond this fails like a JS stack overflow, well before the native stack is at risk.
pub(crate) const MAX_DEPTH: usize = 256;

pub(crate) fn too_deep() -> Error {
    Error::range_error("Maximum call stack size exceeded")
}

/// `parseTOML(input, newlineState)`: yields blocks until the end or the first error.
pub(crate) struct Blocks<'a> {
    parser: Parser<'a>,
    ready: VecDeque<Node>,
    start: Option<Position>,
    failed: bool,
}

impl<'a> Blocks<'a> {
    pub fn new(input: &'a [u16]) -> Self {
        Self {
            parser: Parser { input, cursor: Cursor::new(input), lines: None, depth: 0 },
            ready: VecDeque::new(),
            start: None,
            failed: false,
        }
    }
    /// `continueParsingTOML`: `input` is a suffix of the source that starts at `start`.
    pub fn rebased(input: &'a [u16], start: Position) -> Self {
        Self { start: Some(start), ..Self::new(input) }
    }
    pub fn newlines(&self) -> NewlineScanState {
        self.parser.cursor.tokens.newlines
    }
}

impl Iterator for Blocks<'_> {
    type Item = Result<Node>;
    fn next(&mut self) -> Option<Self::Item> {
        while self.ready.is_empty() {
            if self.failed {
                return None;
            }
            match self.parser.next_blocks() {
                Ok(Some(blocks)) => self.ready.extend(blocks),
                Ok(None) => return None,
                Err(error) => {
                    self.failed = true;
                    return Some(Err(error));
                }
            }
        }
        let block = self.ready.pop_front()?;
        if let Some(start) = self.start {
            rebase_block(&block, start);
        }
        Some(Ok(block))
    }
}

/// Every block of `input`.
pub(crate) fn parse_all(input: &[u16]) -> Result<Vec<Node>> {
    Blocks::new(input).collect()
}

/// Only the first line of the suffix is shifted by the start column.
fn offset_position(position: Position, start: Position) -> Position {
    pos(
        position.line + start.line - 1,
        if position.line == 1 { position.column + start.column } else { position.column },
    )
}

fn rebase_block(block: &Node, start: Position) {
    let mut stack = vec![block.clone()];
    while let Some(node) = stack.pop() {
        let loc = node.loc();
        node.set_loc(Location { start: offset_position(loc.start, start), end: offset_position(loc.end, start) });
        stack.extend(node.key());
        stack.extend(node.value());
        stack.extend(node.item());
        stack.extend(node.items());
    }
}

struct Parser<'a> {
    input: &'a [u16],
    cursor: Cursor<'a>,
    /// Line breaks of the whole input, computed for the first dotted key.
    lines: Option<Vec<usize>>,
    depth: usize,
}

fn is_quoted(raw: &str) -> bool {
    raw.starts_with('"') || raw.starts_with('\'')
}
fn is_inf(raw: &str) -> bool {
    matches!(raw, "inf" | "+inf" | "-inf")
}
fn is_nan(raw: &str) -> bool {
    matches!(raw, "nan" | "+nan" | "-nan")
}
fn unsigned(raw: &str) -> &str {
    raw.strip_prefix(['+', '-']).unwrap_or(raw)
}
fn has_prefix(raw: &str, letter: u8) -> bool {
    let b = unsigned(raw).as_bytes();
    b.first() == Some(&b'0') && b.get(1).is_some_and(|c| c.eq_ignore_ascii_case(&letter))
}
pub(crate) fn is_hex(raw: &str) -> bool {
    has_prefix(raw, b'x')
}
pub(crate) fn is_octal(raw: &str) -> bool {
    has_prefix(raw, b'o')
}
pub(crate) fn is_binary(raw: &str) -> bool {
    has_prefix(raw, b'b')
}
fn has_e(raw: &str) -> bool {
    raw.contains(['e', 'E'])
}

/// `Number(text)` of what can reach it here: a number literal or NaN.
pub(crate) fn js_number(text: &str) -> f64 {
    let text = trim(text);
    if text.len() > 1 && text.starts_with('0') && (is_hex(text) || is_octal(text) || is_binary(text)) {
        // `0_xe` gets here: the package only sees a prefix once the underscores are gone.
        return BigInt::parse(text).map_or(f64::NAN, |value| value.to_f64());
    }
    if re!(r"^[+-]?(?:\d+\.?\d*|\.\d+)(?:[eE][+-]?\d+)?$").find(text).is_none() {
        return f64::NAN;
    }
    text.parse().unwrap_or(f64::NAN)
}

impl<'a> Parser<'a> {
    fn fail<T>(&self, position: Position, message: impl AsRef<str>) -> Result<T> {
        err(self.input, position, message)
    }
    /// `cursor.value!`: the token the caller already checked for, or JS's error for reading past the end.
    fn cur(&self) -> Result<&Token> {
        self.cursor
            .value
            .as_ref()
            .ok_or_else(|| Error::type_error("Cannot read properties of undefined (reading 'raw')"))
    }

    fn next_blocks(&mut self) -> Result<Option<Vec<Node>>> {
        if !self.cursor.next()? {
            return Ok(None);
        }
        let mut out = Vec::new();
        self.walk_block(&mut out)?;
        Ok(Some(out))
    }

    fn validate_bare_key(&self, raw: &str, start: Position) -> Result<()> {
        for (i, unit) in raw.encode_utf16().enumerate() {
            let ok = u8::try_from(unit).is_ok_and(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
            if !ok {
                let ch = String::from_utf16_lossy(&[unit]);
                return self.fail(pos(start.line, start.column + i as i64), format!("Invalid bare key char '{ch}'"));
            }
        }
        Ok(())
    }
    fn reject_multiline_key(&self, raw: &str, at: Position) -> Result<()> {
        if raw.starts_with("\"\"\"") || raw.starts_with("'''") {
            return self.fail(at, "Multiline strings cannot be keys");
        }
        Ok(())
    }
    fn parse_key_string(&self, raw: &str, at: Position) -> Result<String> {
        parse_string(raw).or_else(|e| self.fail(at, e.message()))
    }
    fn validate_underscores(&self, text: &str, at: Position, signed: bool) -> Result<()> {
        if text.ends_with('_') || (if signed { unsigned(text) } else { text }).starts_with('_') {
            return self.fail(at, "Underscore must be between digits");
        }
        if text.contains("__") {
            return self.fail(at, "Consecutive underscores not allowed");
        }
        Ok(())
    }
    fn validate_leading_zeros(&self, raw: &str, at: Position, label: &str) -> Result<()> {
        let plain = raw.replace('_', "");
        let b = unsigned(&plain).as_bytes();
        if b.first() == Some(&b'0')
            && b.get(1).is_some_and(u8::is_ascii_digit)
            && !is_hex(raw)
            && !is_octal(raw)
            && !is_binary(raw)
        {
            return self.fail(at, format!("Leading zeros are not allowed in {label}"));
        }
        Ok(())
    }
    fn validate_exponent(&self, text: &str, full: &str, at: Position) -> Result<()> {
        if re!("_[eE]").find(text).is_some() {
            return self.fail(at, "Underscore before exponent is not allowed");
        }
        if re!("[eE][+-]?_").find(text).is_some() {
            return self.fail(at, "Underscore at start of exponent is not allowed");
        }
        if re!("[eE][+-]?$").find(text).is_some() {
            return self.fail(at, format!("Invalid float \"{full}\": incomplete exponent"));
        }
        if re!(r"[eE][+-]?.*\.").find(text).is_some() {
            return self.fail(at, format!("Invalid float \"{full}\": decimal point not allowed in exponent"));
        }
        Ok(())
    }
    /// `letter` is the prefix's lowercase letter.
    fn validate_prefixed_int(
        &self,
        raw: &str,
        at: Position,
        letter: char,
        valid: impl Fn(char) -> bool,
        name: &str,
        invalid: &str,
    ) -> Result<()> {
        let body = unsigned(raw).get(1..).unwrap_or("");
        if body.starts_with(letter.to_ascii_uppercase()) {
            return self.fail(at, format!("{name} prefix must be lowercase \"0{letter}\""));
        }
        let digits = body.get(1..).unwrap_or("");
        if digits.starts_with('_') {
            return self.fail(at, "Underscore must be between digits");
        }
        if digits.is_empty() {
            return self.fail(at, format!("Incomplete {} number", name.to_lowercase()));
        }
        let plain = digits.replace('_', "");
        if plain.is_empty() || !plain.chars().all(valid) {
            return self.fail(at, invalid);
        }
        if raw.starts_with(['+', '-']) {
            return self.fail(at, format!("{name} numbers cannot have a sign prefix"));
        }
        Ok(())
    }

    fn walk_block(&mut self, out: &mut Vec<Node>) -> Result<()> {
        let token = self.cur()?;
        let start = token.loc.start;
        match token.ty {
            TokenType::Comment => {
                out.push(self.comment()?);
                Ok(())
            }
            TokenType::Bracket => {
                let table = self.table()?;
                out.push(table);
                Ok(())
            }
            TokenType::Literal => self.key_value(out),
            TokenType::Equal => self.fail(start, "Missing key before '='"),
            ty => self.fail(start, format!("Unexpected token \"{}\"", ty.as_str())),
        }
    }

    fn comment(&self) -> Result<Node> {
        let token = self.cur()?;
        Ok(Node::leaf_node(NodeType::Comment, token.loc, &token.raw, Leaf::None))
    }

    /// `[key]` or `[[key]]` with the key-values and comments up to the next header.
    fn table(&mut self) -> Result<Node> {
        let is_table = !self.cursor.peek_is(TokenType::Bracket)?;
        let opening = self.cur()?.clone();
        if is_table && opening.raw != "[" {
            return self.fail(opening.loc.start, format!("Expected table opening \"[\", found {}", opening.raw));
        }
        if !is_table {
            let next = self.cursor.peek()?.cloned();
            let Some(next) = next else {
                return self.fail(opening.loc.start, "Expected \"[[\" for Array of Tables, found end of input");
            };
            if opening.raw != "[" || next.raw != "[" {
                return self.fail(opening.loc.start, format!("Expected \"[[\", found {}{}", opening.raw, next.raw));
            }
            if opening.loc.end != next.loc.start {
                return self.fail(opening.loc.start, "\"[[\" brackets must be adjacent (no whitespace)");
            }
        }

        let key = Node::new(if is_table { NodeType::TableKey } else { NodeType::TableArrayKey }, opening.loc);
        self.cursor.next()?;
        if !is_table {
            self.cursor.next()?;
        }
        if self.cursor.done {
            return self.fail(opening.loc.start, "Expected table key, reached end of file");
        }
        let first = self.cur()?.clone();
        if first.ty == TokenType::Bracket && first.raw == "]" {
            return self.fail(
                first.loc.start,
                if is_table {
                    "Table header [] requires a table name"
                } else {
                    "Array of Tables header [[]] requires a table name"
                },
            );
        }
        self.reject_multiline_key(&first.raw, first.loc.start)?;
        if !is_quoted(&first.raw) {
            self.validate_bare_key(&first.raw, first.loc.start)?;
        }
        let mut parts = vec![self.parse_key_string(&first.raw, first.loc.start)?];
        let mut raw = first.raw.clone();
        let mut loc = first.loc;

        while self.cursor.peek_is(TokenType::Dot)? {
            self.cursor.next()?;
            let dot = self.cur()?.loc;
            self.cursor.next()?;
            let part = self.cur()?.clone();
            if !is_quoted(&part.raw) {
                self.validate_bare_key(&part.raw, part.loc.start)?;
            }
            let before = repeat(" ", dot.start.column - loc.end.column)?;
            let after = repeat(" ", part.loc.start.column - dot.end.column)?;
            loc.end = part.loc.end;
            raw.push_str(&format!("{before}.{after}{}", part.raw));
            parts.push(self.parse_key_string(&part.raw, part.loc.start)?);
        }
        key.set_item(Node::key_node(loc, &raw, parts));
        self.cursor.next()?;

        if let Some(token) = &self.cursor.value
            && token.loc.start.line != opening.loc.start.line
        {
            return self.fail(
                token.loc.start,
                if is_table {
                    "Table header must be single-line"
                } else {
                    "Array of Tables header must be single-line"
                },
            );
        }
        let closing = self.cursor.value.clone();
        let end = if is_table {
            match closing {
                Some(token) if token.raw == "]" => token.loc.end,
                Some(token) => {
                    return self.fail(token.loc.start, format!("Expected table closing \"]\", found {}", token.raw));
                }
                None => return self.fail(loc.end, "Expected table closing \"]\", found end of file"),
            }
        } else {
            let second = self.cursor.peek()?.cloned();
            let (Some(token), Some(second)) = (closing, second) else {
                return self.fail(loc.end, "Expected \"]]\" closing, found end of file");
            };
            if token.raw != "]" || second.raw != "]" {
                return self
                    .fail(token.loc.start, format!("Expected \"]]\" closing, found {}{}", token.raw, second.raw));
            }
            if token.loc.end != second.loc.start {
                return self.fail(token.loc.start, "\"]]\" brackets must be adjacent (no whitespace)");
            }
            self.cursor.next()?;
            second.loc.end
        };
        key.set_end(end);

        // Only a comment may follow the header on its line.
        if let Some(next) = self.cursor.peek()?
            && next.loc.start.line == end.line
            && next.ty != TokenType::Comment
        {
            let at = next.loc.start;
            let kind = if is_table { "table" } else { "Array of Tables" };
            return self.fail(at, format!("Extra content after {kind} header"));
        }

        let mut items = Vec::new();
        while self.cursor.peek()?.is_some_and(|t| t.ty != TokenType::Bracket) {
            self.cursor.next()?;
            self.walk_block(&mut items)?;
        }
        let table = Node::new(
            if is_table { NodeType::Table } else { NodeType::TableArray },
            Location { start: opening.loc.start, end: items.last().map_or(end, Node::end) },
        );
        table.set_key(key);
        *table.items_mut() = items;
        Ok(table)
    }

    /// Pushes the key-value, then the comments found inside its value.
    fn key_value(&mut self, out: &mut Vec<Node>) -> Result<()> {
        let first = self.cur()?.clone();
        let start = first.loc.start;
        if first.raw.ends_with(':') {
            let at = pos(start.line, start.column + first.raw.chars().count() as i64 - 1);
            return self.fail(at, "Use '=' to separate keys and values, not ':'");
        }
        self.reject_multiline_key(&first.raw, start)?;
        if !is_quoted(&first.raw) {
            self.validate_bare_key(&first.raw, start)?;
        }
        let mut parts = vec![self.parse_key_string(&first.raw, start)?];
        let mut raw = first.raw.clone();
        let mut loc = first.loc;

        while self.cursor.peek_is(TokenType::Dot)? {
            self.cursor.next()?;
            let dot = self.cur()?.loc;
            self.cursor.next()?;
            let part = self.cur()?.clone();
            self.reject_multiline_key(&part.raw, part.loc.start)?;
            if !is_quoted(&part.raw) {
                self.validate_bare_key(&part.raw, part.loc.start)?;
            }
            let input = self.input;
            let lines = self.lines.get_or_insert_with(|| find_lines(input));
            let slice = |line: Position, from: i64, to: i64| {
                let text = get_line(input, lines, line);
                let (from, to) = (from.max(0) as usize, (to.max(0) as usize).min(text.len()));
                String::from_utf16_lossy(text.get(from..to).unwrap_or(&[]))
            };
            let before = slice(loc.end, loc.end.column, dot.start.column);
            let after = slice(dot.end, dot.end.column, part.loc.start.column);
            loc.end = part.loc.end;
            raw.push_str(&format!("{before}.{after}{}", part.raw));
            parts.push(self.parse_key_string(&part.raw, part.loc.start)?);
        }
        self.cursor.next()?;

        let Some(token) = self.cursor.value.clone() else {
            return self.fail(loc.end, "Expected \"=\" for key-value");
        };
        if token.loc.start.line != loc.end.line {
            return self.fail(token.loc.start, "\"=\" must be on same line as key");
        }
        if token.ty != TokenType::Equal {
            return self.fail(
                token.loc.start,
                if token.raw == ":" {
                    "Use '=' to separate keys and values, not ':'"
                } else {
                    "Expected \"=\" for key-value"
                },
            );
        }
        let equals = token.loc.start;
        self.cursor.next()?;
        let Some(token) = &self.cursor.value else {
            return self.fail(loc.start, "Expected value, reached EOF");
        };
        if token.loc.start.line != equals.line {
            return self.fail(token.loc.start, "Value must be on same line as '='");
        }

        let mut comments = Vec::new();
        let value = self.walk_value(&mut comments)?;
        let value_end = value.end();
        if let Some(next) = self.cursor.peek()? {
            let (ty, at) = (next.ty, next.loc.start);
            if at.line == value_end.line {
                if ty == TokenType::Dot && matches!(value.ty(), NodeType::Float | NodeType::Integer) {
                    return self.fail(at, "Invalid number: multiple decimal points not allowed");
                }
                if matches!(ty, TokenType::Literal | TokenType::Bracket) {
                    return self.fail(at, "Key/value pairs must be separated by a newline");
                }
            }
        }
        let node = Node::new(NodeType::KeyValue, Location { start: loc.start, end: value_end });
        node.set_key(Node::key_node(loc, &raw, parts));
        node.set_value(value);
        node.equals.set(equals.column);
        out.push(node);
        out.append(&mut comments);
        Ok(())
    }

    fn walk_value(&mut self, comments: &mut Vec<Node>) -> Result<Node> {
        let token = self.cur()?.clone();
        let raw = token.raw.as_str();
        match token.ty {
            TokenType::Literal => {
                if is_quoted(raw) {
                    let value = self.parse_key_string(raw, token.loc.start)?;
                    Ok(Node::leaf_node(NodeType::String, token.loc, raw, Leaf::Str(value.into())))
                } else if raw == "true" || raw == "false" {
                    Ok(Node::leaf_node(NodeType::Boolean, token.loc, "", Leaf::Bool(raw == "true")))
                } else if re!(r"^\d+[-:]\d+").find(raw).is_some() {
                    // Invalid dates must throw instead of being read as integers.
                    self.datetime()
                } else if self.cursor.peek_is(TokenType::Dot)?
                    || is_inf(raw)
                    || is_nan(raw)
                    || (has_e(raw) && !is_hex(raw))
                {
                    self.float()
                } else {
                    self.integer()
                }
            }
            TokenType::Curly | TokenType::Bracket => {
                if self.depth >= MAX_DEPTH {
                    return Err(too_deep());
                }
                self.depth += 1;
                let node = if token.ty == TokenType::Curly {
                    self.inline_table(comments)
                } else {
                    self.inline_array(comments)
                };
                self.depth -= 1;
                node
            }
            TokenType::Dot => self.fail(token.loc.start, "Number cannot start with a dot"),
            _ => self.fail(token.loc.start, "Unrecognized token type"),
        }
    }

    fn datetime(&mut self) -> Result<Node> {
        let Token { mut raw, mut loc, .. } = self.cur()?.clone();
        // `date time`: the time must be a bare literal, not a quoted key that merely contains `5:6`.
        let joins = dates::is_full_date(&raw)
            && self.cursor.peek()?.is_some_and(|t| {
                t.ty == TokenType::Literal
                    && t.raw.starts_with(|c: char| c.is_ascii_digit())
                    && dates::is_full_time(&t.raw)
            });
        if joins {
            self.cursor.next()?;
            let time = self.cur()?;
            loc.end = time.loc.end;
            raw = format!("{raw} {}", time.raw);
        }
        if self.cursor.peek_is(TokenType::Dot)? {
            self.cursor.next()?;
            let dot_end = self.cur()?.loc.end;
            if !self.cursor.peek_is(TokenType::Literal)? {
                return self.fail(dot_end, "Expected fractional value for DateTime");
            }
            self.cursor.next()?;
            let fraction = self.cur()?;
            loc.end = fraction.loc.end;
            raw = format!("{raw}.{}", fraction.raw);
        }
        self.validate_datetime(&raw, loc.start)?;
        let value = if !dates::is_full_date(&raw) {
            TomlDate::local_time(&raw)
        } else if dates::is_date_only(&raw) {
            TomlDate::local_date(&raw)
        } else if dates::is_local_datetime_t(&raw) {
            TomlDate::local_date_time(&raw, false)
        } else if dates::is_local_datetime_space(&raw) {
            TomlDate::local_date_time(&raw, true)
        } else {
            TomlDate::offset_date_time(&raw, dates::is_offset_datetime_space(&raw))
        };
        Ok(Node::leaf_node(NodeType::DateTime, loc, &raw, Leaf::Date(value)))
    }

    fn validate_datetime(&self, raw: &str, at: Position) -> Result<()> {
        if re!(r"\.([Zz]|[+-])").find(raw).is_some() {
            return self.fail(at, format!("\"{raw}\": fractional seconds needs digit after dot"));
        }
        if raw.ends_with(['+', '-']) {
            return self.fail(at, format!("\"{raw}\": offset needs HH:MM"));
        }
        // Date hyphens must not pass for an offset: a time has to come first.
        if re!(r"\d{2}:\d{2}").find(raw).is_some()
            && let Some(m) = re!(r"([+-])(\d+)(:?)(\d*)$").find(raw)
        {
            let group = |i: usize| m.group(i).map_or("", |r| &raw[r]);
            let (full, hours, minutes) = (&raw[m.range()], group(2), group(4));
            let problem = if group(3) != ":" {
                Some("missing colon separator")
            } else if hours.len() != 2 {
                Some("hour must be 2 digits")
            } else if minutes.is_empty() {
                Some("minute required")
            } else if minutes.len() != 2 {
                Some("minute must be 2 digits")
            } else if hours > "23" {
                Some("hour must be 00-23")
            } else if minutes > "59" {
                Some("minute must be 00-59")
            } else {
                None
            };
            if let Some(problem) = problem {
                return self.fail(at, format!("Offset \"{full}\": {problem}"));
            }
        }
        let full =
            re!(r"^(\d{4})-(\d{2})-(\d{2})(?:[Tt ](\d{2}):(\d{2})(?::(\d{2}))?(?:\.\d+)?(?:[Zz]|[+-]\d{2}:\d{2})?)?$")
                .find(raw);
        let time = re!(r"^(\d{2}):(\d{2})(?::(\d{2}))?(?:\.\d+)?$").find(raw);
        if full.is_none() && time.is_none() {
            if re!(r"^\d{4}-\d{2}-\d{2}T$").find(raw).is_some() {
                return self.fail(at, format!("\"{raw}\": 'T' requires time component"));
            }
            if re!(r"^\d{4}-\d{2}-\d{2}[a-su-zA-SU-Z]").find(raw).is_some() {
                return self.fail(at, format!("Invalid date \"{raw}\": unexpected character after date"));
            }
            if re!(r"^\d{4}-\d{2}-\d{2}\d{2}:\d{2}").find(raw).is_some() {
                return self.fail(at, format!("\"{raw}\": missing 'T' or space separator"));
            }
            return self.fail(at, format!("Invalid datetime \"{raw}\""));
        }
        // The digit counts are settled by the shapes above; the ranges are left. A lowercase `t` hides the time
        // from the range check, as in the original.
        let number = |r: Option<std::ops::Range<usize>>| r.and_then(|r| raw[r].parse::<i64>().ok());
        let clock = if let Some(m) = &full {
            let (year, month, day) =
                (number(m.group(1)).unwrap_or(0), number(m.group(2)).unwrap_or(0), number(m.group(3)).unwrap_or(0));
            if !(1..=12).contains(&month) {
                return self.fail(at, format!("\"{raw}\": month must be 01-12"));
            }
            if !(1..=31).contains(&day) {
                return self.fail(at, format!("\"{raw}\": day must be 01-31"));
            }
            let leap = year % 4 == 0 && year % 100 != 0 || year % 400 == 0;
            let last = match month {
                2 => 28 + i64::from(leap),
                4 | 6 | 9 | 11 => 30,
                _ => 31,
            };
            if day > last {
                return self.fail(at, format!("\"{raw}\": day {} invalid for {}", &raw[8..10], &raw[..7]));
            }
            if raw.as_bytes().get(10) == Some(&b't') { None } else { Some((m.group(4), m.group(5), m.group(6))) }
        } else {
            time.map(|m| (m.group(1), m.group(2), m.group(3)))
        };
        if let Some((hour, minute, second)) = clock {
            if number(hour).is_some_and(|h| h > 23) {
                return self.fail(at, format!("\"{raw}\": hour must be 00-23"));
            }
            if number(minute).is_some_and(|m| m > 59) {
                return self.fail(at, format!("\"{raw}\": minute must be 00-59"));
            }
            if number(second).is_some_and(|s| s > 60) {
                return self.fail(at, format!("\"{raw}\": second must be 00-60"));
            }
        }
        Ok(())
    }

    fn float(&mut self) -> Result<Node> {
        let Token { mut raw, mut loc, .. } = self.cur()?.clone();
        let value = if is_inf(&raw) {
            if raw.starts_with('-') { f64::NEG_INFINITY } else { f64::INFINITY }
        } else if is_nan(&raw) {
            // The sign bit carries `-nan` through a round trip.
            let bits = if raw.starts_with('-') { 0xfff8_0000_0000_0000 } else { 0x7ff8_0000_0000_0000 };
            let node = Node::leaf_node(NodeType::Float, loc, &raw, Leaf::Num(f64::from_bits(bits)));
            node.nan_sign.set(raw.chars().next().filter(|c| matches!(c, '+' | '-')));
            return Ok(node);
        } else if self.cursor.peek_is(TokenType::Dot)? {
            if has_e(&raw) && !is_hex(&raw) {
                return self.fail(loc.start, format!("Float \"{raw}\": dot after exponent"));
            }
            self.validate_leading_zeros(&raw, loc.start, "the integer part of a float")?;
            if matches!(unsigned(&raw), "" | "_") {
                return self.fail(loc.start, "Float: digit required before dot");
            }
            self.validate_underscores(&raw, loc.start, true)?;

            self.cursor.next()?;
            let dot_end = self.cur()?.loc.end;
            if !self.cursor.peek_is(TokenType::Literal)? {
                return self.fail(dot_end, "Expected fraction value for Float");
            }
            self.cursor.next()?;
            let fraction = self.cur()?.clone();
            raw = format!("{raw}.{}", fraction.raw);
            loc.end = fraction.loc.end;
            let at = fraction.loc.start;
            if !fraction.raw.starts_with(|c: char| c.is_ascii_digit()) {
                return self.fail(at, format!("Float: fraction must start with digit, found \"{}\"", fraction.raw));
            }
            self.validate_underscores(&fraction.raw, at, false)?;
            self.validate_exponent(&fraction.raw, &raw, at)?;
            js_number(&raw.replace('_', ""))
        } else {
            self.validate_underscores(&raw, loc.start, true)?;
            self.validate_exponent(&raw, &raw, loc.start)?;
            self.validate_leading_zeros(&raw, loc.start, "the integer part of a float")?;
            js_number(&raw.replace('_', ""))
        };
        if value.is_nan() {
            return self.fail(loc.start, format!("Invalid float \"{raw}\""));
        }
        Ok(Node::leaf_node(NodeType::Float, loc, &raw, Leaf::Num(value)))
    }

    fn integer(&mut self) -> Result<Node> {
        let Token { raw, loc, .. } = self.cur()?.clone();
        let at = loc.start;
        if raw != "-0" && raw != "+0" {
            if raw.bytes().take_while(|b| matches!(b, b'+' | b'-')).count() >= 2 {
                return self.fail(at, "Double sign is not allowed in integers");
            }
            self.validate_leading_zeros(&raw, at, "decimal integers")?;
            self.validate_underscores(&raw, at, true)?;
            if is_hex(&raw) {
                let valid = |c: char| c.is_ascii_hexdigit();
                self.validate_prefixed_int(&raw, at, 'x', valid, "Hexadecimal", "Invalid hexadecimal digits")?;
            } else if is_octal(&raw) {
                let invalid = "Invalid octal digits (must be 0-7)";
                self.validate_prefixed_int(&raw, at, 'o', |c| c.is_digit(8), "Octal", invalid)?;
            } else if is_binary(&raw) {
                let invalid = "Invalid binary digits (must be 0 or 1)";
                self.validate_prefixed_int(&raw, at, 'b', |c| c.is_digit(2), "Binary", invalid)?;
            } else {
                let digits = unsigned(&raw).replace('_', "");
                if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
                    return self.fail(at, format!("Invalid integer \"{raw}\""));
                }
            }
        }
        let value = BigInt::parse(&raw.replace('_', "")).map_or(0.0, |v| v.to_f64());
        Ok(Node::leaf_node(NodeType::Integer, loc, &raw, Leaf::Num(value)))
    }

    /// A comma after the last item of an inline container.
    fn take_comma(&self, items: &[Node], container: &str) -> Result<()> {
        let at = self.cur()?.loc.start;
        let Some(previous) = items.last() else {
            return self.fail(at, format!("Leading comma in {container}"));
        };
        if previous.comma.get() {
            return self.fail(at, format!("Consecutive commas in {container}"));
        }
        previous.comma.set(true);
        previous.set_end(at);
        Ok(())
    }

    fn inline_table(&mut self, comments: &mut Vec<Node>) -> Result<Node> {
        let opening = self.cur()?.clone();
        if opening.raw != "{" {
            return self.fail(opening.loc.start, "Expected \"{\" for inline table");
        }
        let mut items: Vec<Node> = Vec::new();
        self.cursor.next()?;
        while let Some(token) = &self.cursor.value {
            let start = token.loc.start;
            if token.ty == TokenType::Curly && token.raw == "}" {
                break;
            }
            if token.ty == TokenType::Comment {
                comments.push(self.comment()?);
            } else if token.ty == TokenType::Comma {
                self.take_comma(&items, "inline table")?;
            } else {
                if items.last().is_some_and(|p| !p.comma.get()) {
                    return self.fail(start, "Missing comma between inline table items");
                }
                let mut blocks = Vec::new();
                self.walk_block(&mut blocks)?;
                let mut blocks = blocks.into_iter();
                if let Some(item) = blocks.next().filter(Node::is_kv) {
                    items.push(inline_item(item));
                    comments.extend(blocks);
                }
            }
            self.cursor.next()?;
        }
        self.close_inline(NodeType::InlineTable, opening.loc, items, '}')
    }

    fn inline_array(&mut self, comments: &mut Vec<Node>) -> Result<Node> {
        let opening = self.cur()?.clone();
        if opening.raw != "[" {
            return self.fail(opening.loc.start, "Expected \"[\" for inline array");
        }
        let mut items: Vec<Node> = Vec::new();
        self.cursor.next()?;
        while let Some(token) = &self.cursor.value {
            let start = token.loc.start;
            if token.ty == TokenType::Bracket && token.raw == "]" {
                break;
            }
            if token.ty == TokenType::Comma {
                self.take_comma(&items, "array")?;
            } else if token.ty == TokenType::Comment {
                comments.push(self.comment()?);
            } else {
                if items.last().is_some_and(|p| !p.comma.get()) {
                    return self.fail(start, "Missing comma between array elements");
                }
                let item = self.walk_value(comments)?;
                items.push(inline_item(item));
            }
            self.cursor.next()?;
        }
        self.close_inline(NodeType::InlineArray, opening.loc, items, ']')
    }

    fn close_inline(&self, ty: NodeType, opening: Location, items: Vec<Node>, closing: char) -> Result<Node> {
        let Some(token) = &self.cursor.value else {
            return self.fail(opening.start, format!("Expected \"{closing}\""));
        };
        let node = Node::new(ty, Location { start: opening.start, end: token.loc.end });
        node.comma_space.set(detect_comma_space(&items));
        *node.items_mut() = items;
        Ok(node)
    }
}

fn inline_item(item: Node) -> Node {
    let node = Node::new(NodeType::InlineItem, item.loc());
    node.set_item(item);
    node
}

/// The gap a separating comma occupies between two inline siblings of one line: 1 for `[1,2]`, 2 for `[1, 2]`. Kept
/// because the writer needs the original spacing after pending edits moved the items.
fn detect_comma_space(items: &[Node]) -> Option<i64> {
    items.windows(2).find_map(|pair| {
        let (end, start) = (pair[0].end(), pair[1].start());
        (end.line == start.line && start.column - end.column >= 1).then_some(start.column - end.column)
    })
}
