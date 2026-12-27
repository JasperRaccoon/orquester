//! Port of packages/api/src/workflows/expressions.ts
//!
//! Automated workflows: the `{{ … }}` expression language (spec §3.3), a hand-written parser and evaluator. The grammar:
//!
//! ```text
//! template   := ( text | "\{{" | "{{" expression "}}" )*
//! expression := path ( "|" filter )*
//! path       := root ( "." ident | "[" index "]" | "[" string "]" )*
//! filter     := ident ( "(" literal ( "," literal )* ")" )?
//! literal    := string | number | true | false | null
//! ```
//!
//! Rules that keep hostile input harmless: a template longer than `MAX_TEMPLATE_LENGTH` is not parsed; a path is at most
//! 32 segments; `__proto__`, `constructor` and `prototype` are refused as keys; `secrets` must name exactly one secret
//! (never the whole store).
//!
//! In this port `unknown` is `serde_json::Value` and `undefined` is `None` (`Some(Value::Null)` is JS `null`). Every
//! offset and length is in UTF-16 units, as in TS.
use std::borrow::Cow;

use indexmap::IndexMap;
use rt::{json, num, str16};
use serde::Serialize;
use serde_json::Value;

// --- Types ---

rt::string_enum! {
    /// What an expression may start with.
    pub enum ExpressionRoot {
        Nodes = "nodes",
        Input = "input",
        Trigger = "trigger",
        Run = "run",
        Project = "project",
        Secrets = "secrets",
        Workflow = "workflow",
        Loop = "loop",
    }
}
pub const EXPRESSION_ROOTS: &[ExpressionRoot] = ExpressionRoot::ALL;

rt::string_enum! {
    /// A filter's name.
    pub enum ExpressionFilterName {
        Json = "json",
        Compact = "compact",
        Default = "default",
        Trim = "trim",
        Lines = "lines",
        First = "first",
        Last = "last",
        Length = "length",
        Upper = "upper",
        Lower = "lower",
    }
}
pub const EXPRESSION_FILTERS: &[ExpressionFilterName] = ExpressionFilterName::ALL;

/// A template longer than this (UTF-16 units) is not parsed: it renders as written, with an error.
pub const MAX_TEMPLATE_LENGTH: usize = 1024 * 1024;
/// Segments after the root.
const MAX_EXPRESSION_PATH_DEPTH: usize = 32;
const MAX_EXPRESSION_FILTERS: usize = 16;
/// A string literal inside an expression (a `default("…")` argument, a `["key"]`).
const MAX_EXPRESSION_LITERAL_LENGTH: usize = 4096;

const FORBIDDEN_KEYS: [&str; 3] = ["__proto__", "constructor", "prototype"];

/// A filter argument: `string | number | boolean | null`.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(untagged)]
pub enum ExpressionLiteral {
    String(String),
    Number(f64),
    Boolean(bool),
    Null,
}

impl From<&ExpressionLiteral> for Value {
    fn from(literal: &ExpressionLiteral) -> Value {
        match literal {
            ExpressionLiteral::String(text) => Value::String(text.clone()),
            ExpressionLiteral::Number(n) => json::number(*n),
            ExpressionLiteral::Boolean(flag) => Value::Bool(*flag),
            ExpressionLiteral::Null => Value::Null,
        }
    }
}

/// One path segment, `string | number`: a key, or a list index (a safe integer, 0 or more).
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize)]
#[serde(untagged)]
pub enum ExpressionPathKey {
    Key(String),
    Index(u64),
}

impl ExpressionPathKey {
    /// The key when the segment is a string, else `None`.
    pub fn as_str(&self) -> Option<&str> {
        match self {
            ExpressionPathKey::Key(key) => Some(key),
            ExpressionPathKey::Index(_) => None,
        }
    }

    /// The index when the segment is a number, else `None`.
    pub fn as_index(&self) -> Option<u64> {
        match self {
            ExpressionPathKey::Key(_) => None,
            ExpressionPathKey::Index(index) => Some(*index),
        }
    }
}

/// `String(key)`.
impl std::fmt::Display for ExpressionPathKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ExpressionPathKey::Key(key) => f.write_str(key),
            ExpressionPathKey::Index(index) => write!(f, "{index}"),
        }
    }
}

impl From<&str> for ExpressionPathKey {
    fn from(key: &str) -> Self {
        ExpressionPathKey::Key(key.to_owned())
    }
}

impl From<u64> for ExpressionPathKey {
    fn from(index: u64) -> Self {
        ExpressionPathKey::Index(index)
    }
}

/// One `| name(args)` of an expression.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ExpressionFilter {
    pub name: ExpressionFilterName,
    pub args: Vec<ExpressionLiteral>,
}

rt::string_enum! {
    /// `.key` spans the identifier; `["key"]` spans the string literal, quotes included.
    pub enum ExpressionKeyStyle {
        Dot = "dot",
        BracketString = "bracket-string",
        BracketIndex = "bracket-index",
    }
}

/// Where one path segment sits in the template source (renames rewrite `nodes.<Name>` in place).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ExpressionKeySpan {
    pub start: usize,
    pub end: usize,
    pub style: ExpressionKeyStyle,
}

/// A well-formed `{{ … }}`.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TemplateExpression {
    pub root: ExpressionRoot,
    pub path: Vec<ExpressionPathKey>,
    pub filters: Vec<ExpressionFilter>,
    /// The whole `{{ … }}` as written.
    pub raw: String,
    /// The expression between the braces, trimmed: how warnings name it.
    pub source: String,
    /// Offset of `{{` in the template.
    pub start: usize,
    /// Offset just past `}}`.
    pub end: usize,
    /// One span per `path` entry.
    pub key_spans: Vec<ExpressionKeySpan>,
}

/// A run of literal text.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct TemplateText {
    /// The text with `\{{` escapes resolved.
    pub text: String,
    pub start: usize,
    pub end: usize,
}

/// One piece of a parsed template.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "kind")]
pub enum TemplateSegment {
    #[serde(rename = "text")]
    Text(TemplateText),
    #[serde(rename = "expr")]
    Expr(TemplateExpression),
}

impl TemplateSegment {
    /// The expression of an `expr` segment, else `None`.
    pub fn as_expr(&self) -> Option<&TemplateExpression> {
        match self {
            TemplateSegment::Expr(expr) => Some(expr),
            TemplateSegment::Text(_) => None,
        }
    }
}

/// Why one `{{ … }}` could not be read.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct TemplateParseError {
    pub message: String,
    /// The offending span in the template (a broken expression renders as its literal text).
    pub start: usize,
    pub end: usize,
    /// The identifier the broken expression starts with, when there is one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub root: Option<String>,
}

/// What `parse_template` found.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct ParsedTemplate {
    pub segments: Vec<TemplateSegment>,
    pub errors: Vec<TemplateParseError>,
}

/// One block's entry under `nodes`. Its key order is the engine's (`{{ nodes.X | json }}` shows it), which always sets
/// `output`: `None` is a key holding `undefined`, left out of the JSON and still counted by `length`.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct ExpressionNodeState {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output: Option<Value>,
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<Value>,
}

/// What an expression reads (§3.2). A `None` root is JS `undefined`: it reads as missing.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ExpressionContext {
    /// Block name -> its state.
    pub nodes: IndexMap<String, ExpressionNodeState>,
    pub input: Option<Value>,
    pub trigger: Option<Value>,
    pub run: Option<Value>,
    pub project: Option<Value>,
    /// name -> value. Only `secrets.NAME` reads it; the store itself is never a value.
    pub secrets: IndexMap<String, String>,
    pub workflow: Option<Value>,
    /// The `loop` namespace (spec 2026-11-10 §7.2): the current block's pass and the feedback the loop
    /// edge carried into it. The engine always sets it (`{ pass: 1 }` outside loops).
    pub r#loop: Option<ExpressionLoopContext>,
}

/// `{{ loop.pass }}` (1-based pass of the current block) and `{{ loop.feedback }}` (absent on pass 1).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ExpressionLoopContext {
    pub pass: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub feedback: Option<String>,
}

// --- Parsing ---

/// Why an expression cannot be read: the message of a `TemplateParseError`.
type Syntax<T> = Result<T, String>;

enum TokenValue {
    Ident(String),
    Number(f64),
    Text(String),
    Punct(char),
}

struct Token {
    v: TokenValue,
    start: usize,
    end: usize,
}

fn unit_is(unit: u16, wanted: char) -> bool {
    unit as u32 == wanted as u32
}

fn is_digit(unit: u16) -> bool {
    matches!(unit, 0x30..=0x39)
}

/// `[A-Za-z_$]`.
fn is_ident_start(unit: u16) -> bool {
    u8::try_from(unit).is_ok_and(|b| b.is_ascii_alphabetic() || b == b'_' || b == b'$')
}

/// `[A-Za-z0-9_$]`.
fn is_ident_part(unit: u16) -> bool {
    is_ident_start(unit) || is_digit(unit)
}

/// The tokens of `src[from..to]`. Works on UTF-16 units: every span is one.
fn tokenize(src: &[u16], from: usize, to: usize) -> Syntax<Vec<Token>> {
    let mut tokens = Vec::new();
    let mut i = from;
    while i < to {
        let ch = src[i];
        let start = i;
        if [' ', '\t', '\n', '\r'].iter().any(|c| unit_is(ch, *c)) {
            i += 1;
            continue;
        }
        if is_ident_start(ch) {
            while i < to && is_ident_part(src[i]) {
                i += 1;
            }
            tokens.push(Token { v: TokenValue::Ident(str16::from_units(&src[start..i])), start, end: i });
            continue;
        }
        if is_digit(ch) || (unit_is(ch, '-') && i + 1 < to && is_digit(src[i + 1])) {
            i += 1;
            while i < to && is_digit(src[i]) {
                i += 1;
            }
            if i + 1 < to && unit_is(src[i], '.') && is_digit(src[i + 1]) {
                i += 1;
                while i < to && is_digit(src[i]) {
                    i += 1;
                }
            }
            let text = str16::from_units(&src[start..i]);
            if text.len() > 32 {
                return Err(format!("The number {}… is too long", str16::slice(&text, 0, 20)));
            }
            tokens.push(Token { v: TokenValue::Number(num::number(&text)), start, end: i });
            continue;
        }
        if unit_is(ch, '"') || unit_is(ch, '\'') {
            let quote = ch;
            let mut value: Vec<u16> = Vec::new();
            i += 1;
            let mut closed = false;
            while i < to {
                let c = src[i];
                if unit_is(c, '\\') {
                    if i + 1 >= to {
                        break;
                    }
                    let next = src[i + 1];
                    value.push(match char::from_u32(next as u32) {
                        Some('n') => '\n' as u16,
                        Some('t') => '\t' as u16,
                        Some('r') => '\r' as u16,
                        _ => next,
                    });
                    i += 2;
                } else if c == quote {
                    i += 1;
                    closed = true;
                    break;
                } else {
                    value.push(c);
                    i += 1;
                }
                if value.len() > MAX_EXPRESSION_LITERAL_LENGTH {
                    return Err(format!("A text literal is longer than {MAX_EXPRESSION_LITERAL_LENGTH} characters"));
                }
            }
            if !closed {
                return Err("A text literal is not closed (missing quote)".into());
            }
            tokens.push(Token { v: TokenValue::Text(str16::from_units(&value)), start, end: i });
            continue;
        }
        if let Some(punct) = ['.', '[', ']', '|', '(', ')', ','].into_iter().find(|c| unit_is(ch, *c)) {
            tokens.push(Token { v: TokenValue::Punct(punct), start, end: i + 1 });
            i += 1;
            continue;
        }
        return Err(format!("Unexpected character \"{}\"", str16::from_units(&[ch])));
    }
    Ok(tokens)
}

fn describe_token(token: Option<&Token>) -> String {
    match token.map(|token| &token.v) {
        None => "the end of the expression".into(),
        Some(TokenValue::Text(_)) => "a text literal".into(),
        Some(TokenValue::Ident(name)) => format!("\"{name}\""),
        Some(TokenValue::Number(n)) => format!("\"{}\"", num::to_string(*n)),
        Some(TokenValue::Punct(c)) => format!("\"{c}\""),
    }
}

/// How many arguments a filter takes: least and most.
fn filter_arity(name: ExpressionFilterName) -> (usize, usize) {
    match name {
        ExpressionFilterName::Default | ExpressionFilterName::Lines => (1, 1),
        ExpressionFilterName::Json
        | ExpressionFilterName::Compact
        | ExpressionFilterName::Trim
        | ExpressionFilterName::First
        | ExpressionFilterName::Last
        | ExpressionFilterName::Length
        | ExpressionFilterName::Upper
        | ExpressionFilterName::Lower => (0, 0),
    }
}

fn check_key(key: &str) -> Syntax<()> {
    if FORBIDDEN_KEYS.contains(&key) { Err(format!("\"{key}\" cannot be read in an expression")) } else { Ok(()) }
}

/// The tokens and how far they are read.
struct Tokens {
    list: Vec<Token>,
    pos: usize,
}

impl Tokens {
    fn peek(&self) -> Option<&Token> {
        self.list.get(self.pos)
    }

    fn next(&mut self) -> Option<&Token> {
        self.pos += 1;
        self.list.get(self.pos - 1)
    }

    fn at_punct(&self, wanted: char) -> bool {
        is_punct(self.peek(), wanted)
    }
}

fn is_punct(token: Option<&Token>, wanted: char) -> bool {
    matches!(token, Some(Token { v: TokenValue::Punct(c), .. }) if *c == wanted)
}

fn join<T: Copy>(names: &[T], as_str: fn(T) -> &'static str) -> String {
    names.iter().map(|name| as_str(*name)).collect::<Vec<_>>().join(", ")
}

fn roots() -> String {
    join(EXPRESSION_ROOTS, ExpressionRoot::as_str)
}

/// The expression in `src[from..to]`, the text between `{{` (at `start`) and `}}`.
fn parse_expression(src: &[u16], start: usize, from: usize, to: usize) -> Syntax<TemplateExpression> {
    let mut tokens = Tokens { list: tokenize(src, from, to)?, pos: 0 };

    let first = tokens.next();
    if first.is_none() {
        return Err("Empty expression".into());
    }
    let Some(Token { v: TokenValue::Ident(name), .. }) = first else {
        return Err(format!("An expression starts with one of {} — not {}", roots(), describe_token(first)));
    };
    let Some(root) = ExpressionRoot::from_name(name) else {
        return Err(format!("Unknown \"{name}\" — an expression starts with one of {}", roots()));
    };
    let mut path: Vec<ExpressionPathKey> = Vec::new();
    let mut key_spans: Vec<ExpressionKeySpan> = Vec::new();

    while tokens.at_punct('.') || tokens.at_punct('[') {
        let dot = is_punct(tokens.next(), '.');
        if path.len() >= MAX_EXPRESSION_PATH_DEPTH {
            return Err(format!("A path is at most {MAX_EXPRESSION_PATH_DEPTH} steps deep"));
        }
        if dot {
            match tokens.next() {
                Some(Token { v: TokenValue::Number(n), .. }) => {
                    let n = num::to_string(*n);
                    return Err(format!("Use [{n}] to read a list item, not .{n}"));
                }
                Some(Token { v: TokenValue::Ident(key), start, end }) => {
                    check_key(key)?;
                    path.push(ExpressionPathKey::Key(key.clone()));
                    key_spans.push(ExpressionKeySpan { start: *start, end: *end, style: ExpressionKeyStyle::Dot });
                }
                key => return Err(format!("Expected a name after \".\", found {}", describe_token(key))),
            }
            continue;
        }
        match tokens.next() {
            Some(Token { v: TokenValue::Number(n), start, end }) => {
                if !num::is_safe_integer(*n) || *n < 0.0 {
                    return Err("A list index is a whole number, 0 or more".into());
                }
                path.push(ExpressionPathKey::Index(*n as u64));
                key_spans.push(ExpressionKeySpan { start: *start, end: *end, style: ExpressionKeyStyle::BracketIndex });
            }
            Some(Token { v: TokenValue::Text(key), start, end }) => {
                check_key(key)?;
                path.push(ExpressionPathKey::Key(key.clone()));
                key_spans.push(ExpressionKeySpan { start: *start, end: *end, style: ExpressionKeyStyle::BracketString });
            }
            key => return Err(format!("Expected a list index or a quoted key after \"[\", found {}", describe_token(key))),
        }
        let close = tokens.next();
        if !is_punct(close, ']') {
            return Err(format!("Expected \"]\", found {}", describe_token(close)));
        }
    }

    let mut filters: Vec<ExpressionFilter> = Vec::new();
    while tokens.at_punct('|') {
        tokens.next();
        let token = tokens.next();
        let Some(Token { v: TokenValue::Ident(name), .. }) = token else {
            return Err(format!("Expected a filter name after \"|\", found {}", describe_token(token)));
        };
        let Some(name) = ExpressionFilterName::from_name(name) else {
            return Err(format!("Unknown filter \"{name}\" — filters: {}", join(EXPRESSION_FILTERS, ExpressionFilterName::as_str)));
        };
        if filters.len() >= MAX_EXPRESSION_FILTERS {
            return Err(format!("At most {MAX_EXPRESSION_FILTERS} filters"));
        }
        let mut args: Vec<ExpressionLiteral> = Vec::new();
        if tokens.at_punct('(') {
            tokens.next();
            if !tokens.at_punct(')') {
                loop {
                    let literal = tokens.next();
                    args.push(match literal.map(|token| &token.v) {
                        Some(TokenValue::Text(text)) => ExpressionLiteral::String(text.clone()),
                        Some(TokenValue::Number(n)) => ExpressionLiteral::Number(*n),
                        Some(TokenValue::Ident(word)) if word == "true" || word == "false" => ExpressionLiteral::Boolean(word == "true"),
                        Some(TokenValue::Ident(word)) if word == "null" => ExpressionLiteral::Null,
                        _ => {
                            let found = describe_token(literal);
                            return Err(format!("A filter argument is a quoted text, a number, true, false or null — not {found}"));
                        }
                    });
                    if !tokens.at_punct(',') {
                        break;
                    }
                    tokens.next();
                }
            }
            let close = tokens.next();
            if !is_punct(close, ')') {
                return Err(format!("Expected \")\", found {}", describe_token(close)));
            }
        }
        let (min, max) = filter_arity(name);
        if args.len() < min || args.len() > max {
            if max == 0 {
                return Err(format!("The filter \"{name}\" takes no arguments"));
            }
            let count = if min == max { min.to_string() } else { format!("{min}–{max}") };
            return Err(format!("The filter \"{name}\" takes {count} argument{}", if max == 1 { "" } else { "s" }));
        }
        if name == ExpressionFilterName::Lines && !matches!(args.first(), Some(ExpressionLiteral::Number(n)) if num::is_safe_integer(*n) && *n >= 0.0) {
            return Err("lines(n) takes a whole number, e.g. lines(20)".into());
        }
        filters.push(ExpressionFilter { name, args });
    }

    let rest = tokens.peek();
    if rest.is_some() {
        return Err(if is_punct(rest, '|') {
            "Unexpected \"|\"".into()
        } else {
            format!("Unexpected {} — use \"|\" before a filter", describe_token(rest))
        });
    }
    let end = to + 2;
    let source = str16::trim(&str16::from_units(&src[from..to])).to_owned();
    Ok(TemplateExpression { root, path, filters, raw: str16::from_units(&src[start..end]), source, start, end, key_spans })
}

/// Where `cc` next stands at or after `from`.
fn find_pair(src: &[u16], c: char, from: usize) -> Option<usize> {
    src.get(from..)?.windows(2).position(|pair| unit_is(pair[0], c) && unit_is(pair[1], c)).map(|at| from + at)
}

/// Finds the `}}` that closes an expression opened at `from`, skipping quoted text.
fn find_close(src: &[u16], from: usize) -> Option<usize> {
    let mut quote: Option<u16> = None;
    let mut i = from;
    while i + 1 < src.len() {
        let ch = src[i];
        if let Some(open) = quote {
            if unit_is(ch, '\\') {
                i += 1;
            } else if ch == open {
                quote = None;
            }
        } else if unit_is(ch, '"') || unit_is(ch, '\'') {
            quote = Some(ch);
        } else if unit_is(ch, '}') && unit_is(src[i + 1], '}') {
            return Some(i);
        }
        i += 1;
    }
    None
}

fn leading_identifier(src: &[u16], from: usize, to: usize) -> Option<String> {
    let head = str16::from_units(&src[from..to.min(from + 64)]);
    rt::re!(r"^\s*([A-Za-z_$][A-Za-z0-9_$]*)").exec(&head).and_then(|m| m.get(1).map(str::to_owned))
}

/// The literal text collected since the last expression.
#[derive(Default)]
struct PendingText {
    text: String,
    start: usize,
}

impl PendingText {
    fn append(&mut self, chunk: &[u16], at: usize) {
        if chunk.is_empty() {
            return;
        }
        if self.text.is_empty() {
            self.start = at;
        }
        self.text.push_str(&str16::from_units(chunk));
    }

    fn flush(&mut self, segments: &mut Vec<TemplateSegment>, end: usize) {
        if !self.text.is_empty() {
            segments.push(TemplateSegment::Text(TemplateText { text: std::mem::take(&mut self.text), start: self.start, end }));
        }
    }
}

/// Parse a template into text and expression segments. A broken expression becomes literal text plus an error.
pub fn parse_template(src: &str) -> ParsedTemplate {
    let length = str16::len(src);
    if length > MAX_TEMPLATE_LENGTH {
        return ParsedTemplate {
            segments: vec![TemplateSegment::Text(TemplateText { text: src.to_owned(), start: 0, end: length })],
            errors: vec![TemplateParseError {
                message: format!("This text is longer than {MAX_TEMPLATE_LENGTH} characters; its {{{{ … }}}} expressions are not read"),
                start: 0,
                end: length,
                root: None,
            }],
        };
    }
    let src = str16::units(src);
    let src = src.as_slice();
    let mut segments: Vec<TemplateSegment> = Vec::new();
    let mut errors: Vec<TemplateParseError> = Vec::new();
    let mut text = PendingText::default();
    let mut i = 0;
    while i < length {
        let Some(open) = find_pair(src, '{', i) else {
            text.append(&src[i..], i);
            break;
        };
        if open > i && unit_is(src[open - 1], '\\') {
            // `\{{`: a literal "{{".
            text.append(&src[i..open - 1], i);
            text.append(&src[open..open + 2], open - 1);
            i = open + 2;
            continue;
        }
        text.append(&src[i..open], i);
        let Some(close) = find_close(src, open + 2).or_else(|| find_pair(src, '}', open + 2)) else {
            errors.push(TemplateParseError {
                message: "An expression is not closed: \"{{\" without \"}}\" (write \\{{ for literal braces)".into(),
                start: open,
                end: length,
                root: leading_identifier(src, open + 2, length),
            });
            text.append(&src[open..], open);
            break;
        };
        let end = close + 2;
        match parse_expression(src, open, open + 2, close) {
            Ok(expr) => {
                text.flush(&mut segments, open);
                segments.push(TemplateSegment::Expr(expr));
            }
            Err(message) => {
                errors.push(TemplateParseError { message, start: open, end, root: leading_identifier(src, open + 2, close) });
                text.append(&src[open..end], open);
            }
        }
        i = end;
    }
    text.flush(&mut segments, length);
    ParsedTemplate { segments, errors }
}

// --- Evaluation ---

/// What one expression read.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ExpressionResult {
    /// `None` (JS `undefined`) when `missing`.
    pub value: Option<Value>,
    /// True when the path read nothing (and no `default` filled it).
    pub missing: bool,
    pub warnings: Vec<String>,
}

/// Where a path has come to: the parts of the context that are structs here, or a value inside it.
enum Reading<'a> {
    Nodes(&'a IndexMap<String, ExpressionNodeState>),
    Node(&'a ExpressionNodeState),
    Loop(&'a ExpressionLoopContext),
    Value(Cow<'a, Value>),
}

impl<'a> Reading<'a> {
    /// What `key` holds; `None` when there is nothing (or `undefined`) there.
    fn read_key(self, key: &ExpressionPathKey) -> Option<Reading<'a>> {
        let name = key.to_string();
        if let Reading::Value(Cow::Borrowed(Value::Array(list))) = self {
            return match key {
                ExpressionPathKey::Index(index) => {
                    usize::try_from(*index).ok().and_then(|index| list.get(index)).map(|item| Reading::Value(Cow::Borrowed(item)))
                }
                ExpressionPathKey::Key(_) if name == "length" => Some(Reading::Value(Cow::Owned(list.len().into()))),
                ExpressionPathKey::Key(_) => None,
            };
        }
        if FORBIDDEN_KEYS.contains(&name.as_str()) {
            return None;
        }
        match self {
            Reading::Nodes(nodes) => nodes.get(&name).map(Reading::Node),
            Reading::Node(node) => match name.as_str() {
                "output" => node.output.as_ref().map(|output| Reading::Value(Cow::Borrowed(output))),
                "status" => Some(Reading::Value(Cow::Owned(node.status.as_str().into()))),
                "error" => node.error.as_ref().map(|error| Reading::Value(Cow::Borrowed(error))),
                _ => None,
            },
            Reading::Loop(state) => match name.as_str() {
                "pass" => Some(Reading::Value(Cow::Owned(state.pass.into()))),
                "feedback" => state.feedback.as_deref().map(|feedback| Reading::Value(Cow::Owned(feedback.into()))),
                _ => None,
            },
            Reading::Value(Cow::Borrowed(Value::Object(map))) => map.get(&name).map(|item| Reading::Value(Cow::Borrowed(item))),
            // A scalar: every owned value is one.
            Reading::Value(_) => None,
        }
    }

    fn into_value(self) -> Cow<'a, Value> {
        match self {
            Reading::Nodes(nodes) => Cow::Owned(json::to_value(nodes)),
            Reading::Node(node) => Cow::Owned(json::to_value(node)),
            Reading::Loop(state) => Cow::Owned(json::to_value(state)),
            Reading::Value(value) => value,
        }
    }
}

fn root_value(ctx: &ExpressionContext, root: ExpressionRoot) -> Option<Reading<'_>> {
    let value = match root {
        ExpressionRoot::Nodes => return Some(Reading::Nodes(&ctx.nodes)),
        ExpressionRoot::Loop => return ctx.r#loop.as_ref().map(Reading::Loop),
        ExpressionRoot::Input => &ctx.input,
        ExpressionRoot::Trigger => &ctx.trigger,
        ExpressionRoot::Run => &ctx.run,
        ExpressionRoot::Project => &ctx.project,
        ExpressionRoot::Workflow => &ctx.workflow,
        // Read on its own: the store is never a value.
        ExpressionRoot::Secrets => return None,
    };
    value.as_ref().map(|value| Reading::Value(Cow::Borrowed(value)))
}

fn format_path(root: &str, path: &[ExpressionPathKey]) -> String {
    let mut out = root.to_owned();
    for key in path {
        match key {
            ExpressionPathKey::Index(index) => out.push_str(&format!("[{index}]")),
            ExpressionPathKey::Key(key) if rt::re!(r"^[A-Za-z_$][A-Za-z0-9_$]*$").test(key) => out.push_str(&format!(".{key}")),
            ExpressionPathKey::Key(key) => out.push_str(&format!("[{}]", json::quote(key))),
        }
    }
    out
}

/// JSON text of a value (`pretty`: 2 spaces; the TS default is `true`), "" for `undefined`; `None` when it cannot be serialized.
pub fn stringify_expression_value(value: Option<&Value>, pretty: bool) -> Option<String> {
    let Some(value) = value else { return Some(String::new()) };
    json::try_stringify(value, if pretty { "  " } else { "" }).ok()
}

/// How a value is inserted into text: a string as is, anything else as pretty JSON, a missing value as "".
pub fn expression_value_to_text(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(text)) => text.clone(),
        _ => stringify_expression_value(value, true).unwrap_or_default(),
    }
}

fn is_empty_for_default(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => true,
        Some(Value::String(text)) => text.is_empty(),
        Some(_) => false,
    }
}

/// `ExpressionResult` before its value is copied out of the context.
struct Evaluated<'a> {
    value: Option<Cow<'a, Value>>,
    missing: bool,
    warnings: Vec<String>,
}

/// Evaluate one parsed expression against a context. Never fails.
pub fn evaluate_expression(expr: &TemplateExpression, ctx: &ExpressionContext) -> ExpressionResult {
    let Evaluated { value, missing, warnings } = evaluate(expr, ctx);
    ExpressionResult { value: value.map(Cow::into_owned), missing, warnings }
}

fn evaluate<'a>(expr: &TemplateExpression, ctx: &'a ExpressionContext) -> Evaluated<'a> {
    let source = &expr.source;
    let mut warnings: Vec<String> = Vec::new();
    let mut missing_at = String::new();
    // `None` exactly while the TS flag `missing` is set: no value here is `undefined` without being missing.
    let mut value: Option<Cow<'a, Value>> = None;
    // Keys of the object read that hold `undefined`: its `Value` does not have them.
    let mut undefined_keys = 0;

    if expr.root == ExpressionRoot::Secrets {
        if let [ExpressionPathKey::Key(name)] = expr.path.as_slice() {
            match ctx.secrets.get(name) {
                Some(secret) => value = Some(Cow::Owned(Value::String(secret.clone()))),
                None => missing_at = format_path("secrets", &expr.path),
            }
        } else {
            warnings.push(format!("{{{{ {source} }}}}: name exactly one secret, e.g. secrets.API_TOKEN"));
            missing_at = format_path("secrets", &expr.path);
        }
    } else {
        match root_value(ctx, expr.root) {
            None => missing_at = expr.root.as_str().to_owned(),
            Some(root) => {
                let mut reading = Some(root);
                for (index, key) in expr.path.iter().enumerate() {
                    reading = reading.and_then(|reading| reading.read_key(key));
                    if reading.is_none() {
                        missing_at = format_path(expr.root.as_str(), &expr.path[..=index]);
                        break;
                    }
                }
                if let Some(Reading::Node(ExpressionNodeState { output: None, .. })) = reading {
                    undefined_keys = 1;
                }
                value = reading.map(Reading::into_value);
            }
        }
    }

    for filter in &expr.filters {
        if filter.name == ExpressionFilterName::Default {
            if is_empty_for_default(value.as_deref()) {
                value = filter.args.first().map(|arg| Cow::Owned(arg.into()));
            }
            continue;
        }
        let Some(current) = value.take() else { continue };
        let text = |text: String| Some(Cow::Owned(Value::String(text)));
        value = match filter.name {
            ExpressionFilterName::Json | ExpressionFilterName::Compact => {
                match stringify_expression_value(Some(&current), filter.name == ExpressionFilterName::Json) {
                    Some(json) => text(json),
                    None => {
                        warnings.push(format!("{{{{ {source} }}}}: the value cannot be written as JSON"));
                        None
                    }
                }
            }
            ExpressionFilterName::Trim => text(str16::trim(&expression_value_to_text(Some(&current))).to_owned()),
            ExpressionFilterName::Upper => text(expression_value_to_text(Some(&current)).to_uppercase()),
            ExpressionFilterName::Lower => text(expression_value_to_text(Some(&current)).to_lowercase()),
            ExpressionFilterName::Lines => {
                let n = match filter.args.first() {
                    Some(ExpressionLiteral::Number(n)) => *n as usize,
                    _ => 0,
                };
                text(rt::re!(r"\r?\n").split_limit(&expression_value_to_text(Some(&current)), n).join("\n"))
            }
            ExpressionFilterName::First | ExpressionFilterName::Last => {
                let first = filter.name == ExpressionFilterName::First;
                let (listed, item) = match &*current {
                    Value::Array(list) => (true, if first { list.first() } else { list.last() }.cloned()),
                    Value::String(text) => {
                        let item = if first { text.chars().next() } else { text.chars().next_back() };
                        (true, item.map(|c| Value::String(c.into())))
                    }
                    _ => (false, None),
                };
                if !listed {
                    warnings.push(format!("{{{{ {source} }}}}: \"{}\" needs a list or a text", filter.name));
                } else if item.is_none() {
                    missing_at = format!("{source} (empty)");
                }
                item.map(Cow::Owned)
            }
            ExpressionFilterName::Length => {
                let length = match &*current {
                    Value::Array(list) => Some(list.len()),
                    Value::String(text) => Some(text.chars().count()),
                    // Only the object the path read gets here: no filter makes one, `first` and `last` take theirs from a list.
                    Value::Object(map) => Some(map.len() + undefined_keys),
                    _ => None,
                };
                if length.is_none() {
                    warnings.push(format!("{{{{ {source} }}}}: \"length\" needs a list, a text or an object"));
                }
                length.map(|length| Cow::Owned(length.into()))
            }
            // Handled above.
            ExpressionFilterName::Default => Some(current),
        };
    }

    let missing = value.is_none();
    if missing && warnings.is_empty() {
        let at = if missing_at.is_empty() { source } else { &missing_at };
        warnings.push(format!("{{{{ {source} }}}} is empty: nothing at {at}"));
    }
    Evaluated { value, missing, warnings }
}

/// `RenderOptions.escapeValue`.
pub type EscapeValue<'a> = Box<dyn Fn(&str) -> String + 'a>;
/// `RenderOptions.insertValue`: the evaluated value (`None` when missing) and the expression it came from.
pub type InsertValue<'a> = Box<dyn Fn(Option<&Value>, &TemplateExpression) -> String + 'a>;

/// Options of `render_template`. The hooks run synchronously, so they may borrow from the caller.
#[derive(Default)]
pub struct RenderOptions<'a> {
    /// Applied to every inserted value (e.g. `escape_prompt_variables` before the `{variables}` pass).
    pub escape_value: Option<EscapeValue<'a>>,
    /// Turns an evaluated expression's value into the text inserted, in place of the default
    /// (`expression_value_to_text`, then `escape_value`): it knows which expression the value came from,
    /// so it can treat some sources differently (an agent prompt frames untrusted data).
    pub insert_value: Option<InsertValue<'a>>,
    /// Stop once the text is this many UTF-16 units long: it is cut there, `truncated` is set, and no
    /// expression after the cut is evaluated (nor warns). Unlimited when absent.
    pub max_length: Option<usize>,
}

/// A rendered template.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct RenderResult {
    pub text: String,
    pub warnings: Vec<String>,
    /// `Some(true)` when `max_length` cut the text, else absent.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub truncated: Option<bool>,
}

/// `text` cut to `max` UTF-16 units, never leaving half a surrogate pair.
fn cut_text(mut text: String, max: usize) -> String {
    // The byte index of a unit inside a pair is that of the whole character.
    text.truncate(str16::byte_index(&text, max));
    text
}

fn parse_error_warning(error: &TemplateParseError) -> String {
    format!("Template error: {}", error.message)
}

/// Render a template to text. Missing values insert "" and warn; broken expressions stay as written and warn.
pub fn render_template(src: &str, ctx: &ExpressionContext, opts: RenderOptions<'_>) -> RenderResult {
    let parsed = parse_template(src);
    let mut warnings: Vec<String> = parsed.errors.iter().map(parse_error_warning).collect();
    let mut text = String::new();
    let mut length = 0;
    for segment in &parsed.segments {
        let from = text.len();
        match segment {
            TemplateSegment::Text(literal) => text.push_str(&literal.text),
            TemplateSegment::Expr(expr) => {
                let result = evaluate(expr, ctx);
                warnings.extend(result.warnings);
                let value = result.value.as_deref();
                if let Some(insert_value) = &opts.insert_value {
                    text.push_str(&insert_value(value, expr));
                } else {
                    let inserted = expression_value_to_text(value);
                    match &opts.escape_value {
                        Some(escape_value) => text.push_str(&escape_value(&inserted)),
                        None => text.push_str(&inserted),
                    }
                }
            }
        }
        if let Some(max) = opts.max_length {
            length += str16::len(&text[from..]);
            if length > max {
                return RenderResult { text: cut_text(text, max), warnings, truncated: Some(true) };
            }
        }
    }
    RenderResult { text, warnings, truncated: None }
}

/// The single expression a template consists of (whitespace around it allowed), else `None`.
pub fn single_expression(src: &str) -> Option<TemplateExpression> {
    let parsed = parse_template(src);
    if !parsed.errors.is_empty() {
        return None;
    }
    let mut found = None;
    for segment in parsed.segments {
        match segment {
            TemplateSegment::Text(literal) if !str16::trim(&literal.text).is_empty() => return None,
            TemplateSegment::Text(_) => {}
            TemplateSegment::Expr(_) if found.is_some() => return None,
            TemplateSegment::Expr(expr) => found = Some(expr),
        }
    }
    found
}

/// `Pick<RenderOptions, "maxLength">`.
#[derive(Clone, Copy, Debug, Default)]
pub struct RenderValueOptions {
    /// As in `RenderOptions`; it cuts text, never a lone expression's value.
    pub max_length: Option<usize>,
}

/// What `render_template_value` answers.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct RenderValueResult {
    /// `None` is JS `undefined`: a lone expression that read nothing.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value: Option<Value>,
    pub warnings: Vec<String>,
    /// `Some(true)` when `max_length` cut the text, else absent.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub truncated: Option<bool>,
}

/// Render a template to a VALUE: a template that is exactly one `{{ … }}` (whitespace around it
/// allowed) yields the raw value (a number stays a number, an object an object, a missing path
/// `None`); anything else renders to text.
pub fn render_template_value(src: &str, ctx: &ExpressionContext, opts: RenderValueOptions) -> RenderValueResult {
    if let Some(single) = single_expression(src) {
        let result = evaluate_expression(&single, ctx);
        return RenderValueResult { value: result.value, warnings: result.warnings, truncated: None };
    }
    let rendered = render_template(src, ctx, RenderOptions { max_length: opts.max_length, ..Default::default() });
    RenderValueResult { value: Some(Value::String(rendered.text)), warnings: rendered.warnings, truncated: rendered.truncated }
}

// --- Static analysis (validation, renames) ---

/// One well-formed expression's path.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct TemplateReference {
    pub root: ExpressionRoot,
    pub path: Vec<ExpressionPathKey>,
    pub source: String,
    pub start: usize,
    pub end: usize,
}

/// Every well-formed expression's path, in order.
pub fn template_references(src: &str) -> Vec<TemplateReference> {
    if !src.contains("{{") {
        return Vec::new();
    }
    parse_template(src)
        .segments
        .into_iter()
        .filter_map(|segment| match segment {
            TemplateSegment::Expr(TemplateExpression { root, path, source, start, end, .. }) => {
                Some(TemplateReference { root, path, source, start, end })
            }
            TemplateSegment::Text(_) => None,
        })
        .collect()
}

/// True when the text uses (or tries to use) a workflow expression: a well-formed `{{ … }}`, or a
/// broken one that starts with a root name. `{{.State}}`-style text (a Go template in a docker
/// command) is not a workflow expression; `\{{` is an escape.
pub fn has_template(src: &str) -> bool {
    if !src.contains("{{") {
        return false;
    }
    let parsed = parse_template(src);
    parsed.segments.iter().any(|segment| segment.as_expr().is_some())
        || parsed.errors.iter().any(|error| error.root.as_deref().is_some_and(|root| ExpressionRoot::from_name(root).is_some()))
}

/// Rewrite every `nodes.<from_name>` (and `nodes["from_name"]`) reference to `to_name`, leaving the rest
/// of the text byte-for-byte as written. Broken expressions are not touched.
pub fn rewrite_node_references(src: &str, from_name: &str, to_name: &str) -> String {
    if from_name == to_name || !src.contains("{{") {
        return src.to_owned();
    }
    let units = str16::units(src);
    let mut out = String::with_capacity(src.len());
    let mut copied = 0;
    for segment in parse_template(src).segments {
        let TemplateSegment::Expr(expr) = segment else { continue };
        if expr.root != ExpressionRoot::Nodes || expr.path.first().and_then(ExpressionPathKey::as_str) != Some(from_name) {
            continue;
        }
        let Some(span) = expr.key_spans.first() else { continue };
        let text = match span.style {
            ExpressionKeyStyle::Dot => to_name.to_owned(),
            ExpressionKeyStyle::BracketString => {
                let quote = if unit_is(units[span.start], '\'') { '\'' } else { '"' };
                format!("{quote}{to_name}{quote}")
            }
            ExpressionKeyStyle::BracketIndex => continue,
        };
        out.push_str(&str16::from_units(&units[copied..span.start]));
        out.push_str(&text);
        copied = span.end;
    }
    out.push_str(&str16::from_units(&units[copied..]));
    out
}

#[cfg(test)]
#[path = "expressions_test.rs"]
mod expressions_test;
