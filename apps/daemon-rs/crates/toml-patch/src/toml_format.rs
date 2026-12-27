//! Port of `toml-format.ts`: the output options, their detection from a document and the validation of partial ones.
use crate::cst::{Node, NodeType};
use crate::decode_utf8::{has_leading_bom, strip_leading_bom};
use crate::js::{split_lines, trim, trim_start, warn};
use crate::parse_toml::parse_all;
use rt_core::{Error, Result};
use serde_json::{Map, Value};

/// The line break of the output.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum NewLine {
    #[default]
    Lf,
    CrLf,
}
impl NewLine {
    /// The characters.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Lf => "\n",
            Self::CrLf => "\r\n",
        }
    }
    /// `normalizeNewLine`: the characters, their escaped spelling, or `LF`/`CRLF`/`UNIX`/`DOS` in any case.
    pub fn parse(value: &str) -> Result<Self> {
        let name = value.to_uppercase();
        match (value, name.as_str()) {
            ("\n" | "\\n", _) | (_, "LF" | "UNIX") => Ok(Self::Lf),
            ("\r\n" | "\\r\\n", _) | (_, "CRLF" | "DOS") => Ok(Self::CrLf),
            _ => Err(Error::type_error("Invalid newLine value: expected LF or CRLF")),
        }
    }
}

/// When an inline array or table is written one item per line.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MultilineContainerMode {
    /// `'auto'`: single-line, except where the document or a comment asks otherwise.
    #[default]
    Auto,
    /// `'parent'`: like the container around it.
    Parent,
    /// `true` or `false`.
    Always(bool),
    /// A number: from this nesting depth on.
    FromDepth(u32),
}

/// Every output option; `TomlFormat::default()` holds the package's defaults.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TomlFormat {
    /// `\n` or `\r\n` (`\n`).
    pub new_line: NewLine,
    /// How many newlines end the output (1).
    pub trailing_newline: i64,
    /// A comma after the last inline item (false).
    pub trailing_comma: bool,
    /// `{ a = 1 }` rather than `{a = 1}` (true).
    pub bracket_spacing: bool,
    /// Writes a U+FEFF first (false).
    pub leading_bom: bool,
    /// The nesting depth from which tables are inline (1: only top-level tables get a header).
    pub inline_table_start: u32,
    /// Writes a midnight date-time as a date (false).
    pub truncate_zero_time_in_dates: bool,
    /// Indents the rows of multi-line inline containers with tabs (false).
    pub use_tabs_for_indentation: bool,
    /// Columns per indentation level (2; 1 with tabs).
    pub indent_width: i64,
    /// Decimals every number is padded to (0).
    pub minimum_decimals: i64,
    /// Fractional-second digits every time is padded to (0).
    pub minimum_time_decimals: i64,
    /// Reorders the existing document to the new value's key order (false).
    pub update_order: bool,
    /// When inline tables go one member per line (`Auto`).
    pub multiline_table: MultilineContainerMode,
    /// When inline arrays go one element per line (`Auto`).
    pub multiline_array: MultilineContainerMode,
    /// `\u00FF` rather than `\u00ff` (true).
    pub escape_sequence_upper_case: bool,
}

impl Default for TomlFormat {
    fn default() -> Self {
        Self {
            new_line: NewLine::Lf,
            trailing_newline: 1,
            trailing_comma: false,
            bracket_spacing: true,
            leading_bom: false,
            inline_table_start: 1,
            truncate_zero_time_in_dates: false,
            use_tabs_for_indentation: false,
            indent_width: 2,
            minimum_decimals: 0,
            minimum_time_decimals: 0,
            update_order: false,
            multiline_table: MultilineContainerMode::Auto,
            multiline_array: MultilineContainerMode::Auto,
            escape_sequence_upper_case: true,
        }
    }
}

impl TomlFormat {
    /// `TomlFormat.autoDetectFormat(text)`: the options the document itself was written with.
    pub fn auto_detect(toml: &str) -> Self {
        Self::auto_detect_with(toml, None)
    }
    pub(crate) fn auto_detect_with(toml: &str, tree: Option<&[Node]>) -> Self {
        let content = strip_leading_bom(toml);
        let parsed;
        // A malformed document falls back to the defaults.
        let nodes = match tree {
            Some(nodes) => nodes,
            None => {
                parsed = parse_all(&content.encode_utf16().collect::<Vec<_>>()).unwrap_or_default();
                &parsed
            }
        };
        let tabs = detect_tabs_for_indentation(content);
        Self {
            leading_bom: has_leading_bom(toml),
            new_line: detect_newline(content),
            trailing_newline: count_trailing_newlines(content),
            trailing_comma: detect_trailing_comma(nodes),
            bracket_spacing: detect_bracket_spacing(content, nodes),
            use_tabs_for_indentation: tabs,
            indent_width: if tabs { 1 } else { detect_indent_width(content, nodes) },
            escape_sequence_upper_case: nodes.iter().find_map(find_escape_case).unwrap_or(true),
            ..Self::default()
        }
    }
}

/// Some of the options (`Partial<TomlFormat>`): the rest come from the defaults (`stringify`) or from the document
/// (`patch`). The fields are those of [`TomlFormat`]; `..Default::default()` leaves the others out.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PartialTomlFormat {
    pub new_line: Option<NewLine>,
    pub trailing_newline: Option<i64>,
    pub trailing_comma: Option<bool>,
    pub bracket_spacing: Option<bool>,
    pub leading_bom: Option<bool>,
    pub inline_table_start: Option<u32>,
    pub truncate_zero_time_in_dates: Option<bool>,
    pub use_tabs_for_indentation: Option<bool>,
    pub indent_width: Option<i64>,
    pub minimum_decimals: Option<i64>,
    pub minimum_time_decimals: Option<i64>,
    pub update_order: Option<bool>,
    pub multiline_table: Option<MultilineContainerMode>,
    pub multiline_array: Option<MultilineContainerMode>,
    pub escape_sequence_upper_case: Option<bool>,
}

const PROPERTIES: [&str; 15] = [
    "newLine",
    "trailingNewline",
    "trailingComma",
    "bracketSpacing",
    "leadingBom",
    "inlineTableStart",
    "truncateZeroTimeInDates",
    "useTabsForIndentation",
    "indentWidth",
    "minimumDecimals",
    "minimumTimeDecimals",
    "updateOrder",
    "multilineTable",
    "multilineArray",
    "escapeSequenceUpperCase",
];

impl PartialTomlFormat {
    /// `validateFormatObject`: the options as a JS object holds them. Unknown ones are ignored with a warning,
    /// mistyped ones are a `TypeError` naming each.
    pub fn from_json(format: &Map<String, Value>) -> Result<Self> {
        let unsupported: Vec<&str> = format.keys().map(String::as_str).filter(|k| !PROPERTIES.contains(k)).collect();
        if !unsupported.is_empty() {
            warn(&format!(
                "toml-patch: Ignoring unsupported format properties: {}. Supported properties are: {}",
                unsupported.join(", "),
                PROPERTIES.join(", ")
            ));
        }
        let invalid: Vec<String> = format
            .iter()
            .filter(|(k, _)| PROPERTIES.contains(&k.as_str()))
            .filter_map(|(k, v)| expected(k, v).map(|e| format!("{k} (expected {e}, got {})", type_of(v))))
            .collect();
        if !invalid.is_empty() {
            return Err(Error::type_error(format!("Invalid types for format properties: {}", invalid.join(", "))));
        }
        let get = |k: &str| format.get(k).filter(|v| !v.is_null());
        let flag = |k: &str| get(k).and_then(Value::as_bool);
        let int = |k: &str| get(k).and_then(Value::as_f64).map(|n| n as i64);
        let mode = |k: &str| {
            get(k).map(|v| match v {
                Value::Bool(b) => MultilineContainerMode::Always(*b),
                Value::Number(n) => MultilineContainerMode::FromDepth(n.as_f64().unwrap_or(0.0) as u32),
                Value::String(s) if s == "parent" => MultilineContainerMode::Parent,
                _ => MultilineContainerMode::Auto,
            })
        };
        Ok(Self {
            new_line: get("newLine").and_then(Value::as_str).map(NewLine::parse).transpose()?,
            // `true` repeats the newline once.
            trailing_newline: flag("trailingNewline").map(i64::from).or_else(|| int("trailingNewline")),
            trailing_comma: flag("trailingComma"),
            bracket_spacing: flag("bracketSpacing"),
            leading_bom: flag("leadingBom"),
            // `null` resolves to the constructor's default, not to the fallback's value, which is never detected.
            inline_table_start: int("inlineTableStart").map(|n| n as u32),
            truncate_zero_time_in_dates: flag("truncateZeroTimeInDates"),
            use_tabs_for_indentation: flag("useTabsForIndentation"),
            indent_width: int("indentWidth"),
            minimum_decimals: int("minimumDecimals"),
            minimum_time_decimals: int("minimumTimeDecimals"),
            update_order: flag("updateOrder"),
            multiline_table: mode("multilineTable"),
            multiline_array: mode("multilineArray"),
            escape_sequence_upper_case: flag("escapeSequenceUpperCase"),
        })
    }

    /// These options over `fallback`'s.
    pub fn resolve(&self, fallback: &TomlFormat) -> TomlFormat {
        let tabs = self.use_tabs_for_indentation.unwrap_or(fallback.use_tabs_for_indentation);
        TomlFormat {
            new_line: self.new_line.unwrap_or(fallback.new_line),
            trailing_newline: self.trailing_newline.unwrap_or(fallback.trailing_newline),
            trailing_comma: self.trailing_comma.unwrap_or(fallback.trailing_comma),
            bracket_spacing: self.bracket_spacing.unwrap_or(fallback.bracket_spacing),
            leading_bom: self.leading_bom.unwrap_or(fallback.leading_bom),
            inline_table_start: self.inline_table_start.unwrap_or(fallback.inline_table_start),
            truncate_zero_time_in_dates: self
                .truncate_zero_time_in_dates
                .unwrap_or(fallback.truncate_zero_time_in_dates),
            use_tabs_for_indentation: tabs,
            indent_width: if tabs { 1 } else { self.indent_width.unwrap_or(fallback.indent_width) },
            minimum_decimals: self.minimum_decimals.unwrap_or(fallback.minimum_decimals),
            minimum_time_decimals: self.minimum_time_decimals.unwrap_or(fallback.minimum_time_decimals),
            update_order: self.update_order.unwrap_or(fallback.update_order),
            multiline_table: self.multiline_table.unwrap_or(fallback.multiline_table),
            multiline_array: self.multiline_array.unwrap_or(fallback.multiline_array),
            escape_sequence_upper_case: self.escape_sequence_upper_case.unwrap_or(fallback.escape_sequence_upper_case),
        }
    }
}

fn type_of(value: &Value) -> &'static str {
    match value {
        Value::Null | Value::Array(_) | Value::Object(_) => "object",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
    }
}

/// What the property should have been, `None` when the value is fine.
fn expected(property: &str, value: &Value) -> Option<&'static str> {
    let integer_from = |min: f64| value.is_null() || value.as_f64().is_some_and(|n| n.fract() == 0.0 && n >= min);
    let (ok, expected) = match property {
        "newLine" => (value.is_string(), "string"),
        "trailingNewline" => (value.is_boolean() || value.is_number(), "boolean or number"),
        "inlineTableStart" | "minimumDecimals" | "minimumTimeDecimals" => {
            (integer_from(0.0), "non-negative integer or undefined")
        }
        "indentWidth" => (integer_from(1.0), "positive integer or undefined"),
        "multilineTable" | "multilineArray" => (
            value.is_boolean() || integer_from(0.0) || matches!(value.as_str(), Some("auto" | "parent")),
            "boolean, non-negative integer, \"auto\" or \"parent\"",
        ),
        _ => (value.is_boolean(), "boolean"),
    };
    (!ok).then_some(expected)
}

/// The `format` argument: a full format is taken as is, a partial one is completed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FormatArg {
    /// All options.
    Full(TomlFormat),
    /// Some options.
    Partial(PartialTomlFormat),
}
impl From<TomlFormat> for FormatArg {
    fn from(f: TomlFormat) -> Self {
        Self::Full(f)
    }
}
impl From<&TomlFormat> for FormatArg {
    fn from(f: &TomlFormat) -> Self {
        Self::Full(f.clone())
    }
}
impl From<PartialTomlFormat> for FormatArg {
    fn from(f: PartialTomlFormat) -> Self {
        Self::Partial(f)
    }
}
impl FormatArg {
    /// `resolveTomlFormat(format, fallback)`.
    pub(crate) fn resolve(self, fallback: impl FnOnce() -> TomlFormat) -> TomlFormat {
        match self {
            Self::Full(format) => format,
            Self::Partial(partial) => partial.resolve(&fallback()),
        }
    }
}

/// The first inline container with items decides.
fn detect_trailing_comma(nodes: &[Node]) -> bool {
    fn find(node: &Node) -> Option<bool> {
        if node.is_inline() {
            return node.last_item().map(|last| last.comma.get());
        }
        if node.is_kv() {
            return find(&node.v());
        }
        node.items_ref().iter().find_map(find)
    }
    nodes.iter().find_map(find).unwrap_or(false)
}

/// The first inline container decides, whatever follows its bracket.
fn detect_bracket_spacing(text: &str, nodes: &[Node]) -> bool {
    fn find(node: &Node) -> Option<Node> {
        if node.is_inline() {
            return Some(node.clone());
        }
        if let Some(found) = node.items_ref().iter().find_map(|child| find(child).or_else(|| find(&child.item()?))) {
            return Some(found);
        }
        node.value().and_then(|v| find(&v)).or_else(|| node.item().and_then(|i| find(&i)))
    }
    let Some(container) = nodes.iter().find_map(find) else { return true };
    // The opening bracket is always in the text at the node's start; what follows it is the next character, a line
    // break included when the container goes on.
    let loc = container.loc();
    let lines = split_lines(text);
    let line: Vec<u16> =
        lines.get((loc.start.line - 1).max(0) as usize).copied().unwrap_or("").encode_utf16().collect();
    match line.get(loc.start.column as usize + 1) {
        Some(unit) => char::from_u32(u32::from(*unit)).is_some_and(crate::js::is_ws),
        None => loc.end.line > loc.start.line,
    }
}

/// The first line feed decides.
pub(crate) fn detect_newline(text: &str) -> NewLine {
    match text.find('\n') {
        Some(at) if text[..at].ends_with('\r') => NewLine::CrLf,
        _ => NewLine::Lf,
    }
}

pub(crate) fn count_trailing_newlines(text: &str) -> i64 {
    let mut count = 0;
    let mut rest = text;
    while let Some(head) = rest.strip_suffix('\n') {
        count += 1;
        rest = head.strip_suffix('\r').unwrap_or(head);
    }
    count
}

/// Whether the raw text's first hex escape has uppercase digits, `None` without one.
fn escape_case_of_raw(raw: &str) -> Option<bool> {
    let b = raw.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'\\' {
            let count = match b.get(i + 1)? {
                // The second backslash is content: `\\uabcd` holds no escape.
                b'\\' => {
                    i += 2;
                    continue;
                }
                b'x' => 2,
                b'u' => 4,
                b'U' => 8,
                _ => 0,
            };
            if let Some(digits) = b.get(i + 2..i + 2 + count)
                && count > 0
                && digits.iter().all(u8::is_ascii_hexdigit)
            {
                return Some(digits.iter().any(u8::is_ascii_uppercase));
            }
        }
        i += 1;
    }
    None
}

fn find_escape_case(node: &Node) -> Option<bool> {
    if node.ty() == NodeType::String {
        return escape_case_of_raw(&node.raw());
    }
    node.key()
        .and_then(|n| find_escape_case(&n))
        .or_else(|| node.item().and_then(|n| find_escape_case(&n)))
        .or_else(|| node.value().and_then(|n| find_escape_case(&n)))
        .or_else(|| node.items_ref().iter().find_map(find_escape_case))
}

/// Tabs win when at least as common as spaces among the first five indented lines.
fn detect_tabs_for_indentation(text: &str) -> bool {
    let (mut tabs, mut spaces) = (0, 0);
    for line in split_lines(text) {
        match line.as_bytes().first() {
            Some(b'\t') => tabs += 1,
            Some(b' ') => spaces += 1,
            _ => {}
        }
        if tabs + spaces >= 5 {
            break;
        }
    }
    tabs > 0 && tabs >= spaces
}

/// The smallest indentation of a row inside a multi-line container, or else of any content line.
fn detect_indent_width(text: &str, nodes: &[Node]) -> i64 {
    let lines = split_lines(text);
    let leading = |line: &str| (line.len() - line.trim_start_matches(' ').len()) as i64;
    let mut widths: Vec<i64> = Vec::new();
    fn visit(node: &Node, container_start: Option<i64>, row: &mut impl FnMut(i64)) {
        let start = node.start().line;
        let container = node.is_section() || node.is_inline();
        if container_start.is_some_and(|c| start > c)
            && (container || node.is_kv() || node.is_inline_item() || node.is_comment())
        {
            row(start);
        }
        let next = if container && node.is_multiline() { Some(start) } else { container_start };
        for item in node.items_ref().iter() {
            visit(item, next, row);
        }
        if let Some(item) = node.item() {
            visit(&item, next, row);
        }
        if let Some(value) = node.value() {
            visit(&value, next, row);
        }
    }
    let mut row = |line: i64| widths.push(leading(lines.get((line - 1) as usize).copied().unwrap_or("")));
    for node in nodes {
        visit(node, None, &mut row);
    }
    if let Some(width) = widths.into_iter().filter(|w| *w > 0).min() {
        return width;
    }
    // Blank lines and comments do not count: a banner must not become the indent.
    lines
        .iter()
        .filter(|l| !trim(l).is_empty() && !trim_start(l).starts_with('#'))
        .map(|l| leading(l))
        .filter(|w| *w > 0)
        .min()
        .unwrap_or(2)
}
