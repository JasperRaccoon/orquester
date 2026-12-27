//! Port of `generate.ts`: new nodes, laid out from the origin.
use crate::cst::{Leaf, Node, NodeType};
use crate::date_format::{DateKind, TomlDate, pad_fractional_seconds};
use crate::escape_preference::{EscapeMode, escape_basic, escape_string_content};
use crate::js::{is_bare_key, len16, number_to_string, split_lines};
use crate::line_ending_backslash::rebuild_line_continuation;
use crate::literal_string::{can_use_literal_string, can_use_multiline_literal};
use crate::location::{Location, Position, pos, span, zero};
use crate::utils::{
    is_basic_string, is_literal_string, is_multiline_basic_string, is_multiline_literal_string, is_negative_nan,
};
use crate::value::BigInt;
use crate::writer::shift_node_with;
use rt_core::{Error, Result};

fn first_line(columns: i64) -> Location {
    Location { start: zero(), end: pos(1, columns) }
}

pub(crate) fn generate_document() -> Node {
    Node::empty_document()
}

/// `[key]` or `[[key]]`; the brackets take `width` columns on each side.
fn generate_section(ty: NodeType, key_ty: NodeType, width: i64, key: &[String], upper_case: bool) -> Node {
    let raw = key_to_raw(key, upper_case);
    let length = len16(&raw);
    let header = Node::new(key_ty, first_line(length + 2 * width));
    let loc = Location { start: pos(1, width), end: pos(1, length + width) };
    header.set_item(Node::key_node(loc, &raw, key.to_vec()));
    let section = Node::new(ty, header.loc());
    section.set_key(header);
    section
}
pub(crate) fn generate_table(key: &[String], upper_case: bool) -> Node {
    generate_section(NodeType::Table, NodeType::TableKey, 1, key, upper_case)
}
pub(crate) fn generate_table_array(key: &[String], upper_case: bool) -> Node {
    generate_section(NodeType::TableArray, NodeType::TableArrayKey, 2, key, upper_case)
}

pub(crate) fn generate_key_value(
    key: &[String],
    value: Node,
    shift_multiline_end: bool,
    upper_case: bool,
) -> Result<Node> {
    let key = generate_key(key, upper_case);
    let column = key.end().column;
    // The value may come from its own round trip and sit on a later line than the key.
    let at = value.start();
    shift_node_with(&value, span(1 - at.line, column + 3 - at.column), true, shift_multiline_end)?;
    let node = Node::new(NodeType::KeyValue, Location { start: key.start(), end: value.end() });
    node.set_key(key);
    node.set_value(value);
    node.equals.set(column + 1);
    Ok(node)
}

fn quote_toml_string(value: &str, upper_case: bool) -> String {
    format!("\"{}\"", escape_basic(value, upper_case))
}

pub(crate) fn key_to_raw(key: &[String], upper_case: bool) -> String {
    let parts: Vec<String> =
        key.iter().map(|p| if is_bare_key(p) { p.clone() } else { quote_toml_string(p, upper_case) }).collect();
    parts.join(".")
}

pub(crate) fn generate_key(key: &[String], upper_case: bool) -> Node {
    let raw = key_to_raw(key, upper_case);
    Node::key_node(first_line(len16(&raw)), &raw, key.to_vec())
}

fn string_node(value: &str, raw: &str) -> Node {
    Node::leaf_node(NodeType::String, Location { start: zero(), end: end_location(raw) }, raw, Leaf::Str(value.into()))
}

fn end_location(raw: &str) -> Position {
    let lines = split_lines(raw);
    pos(lines.len() as i64, len16(lines.last().copied().unwrap_or("")))
}

/// A string node; with `existing_raw`, of the same string kind and escaping style where the value allows it.
pub(crate) fn generate_string(value: &str, existing_raw: Option<&str>, upper_case: bool) -> Result<Node> {
    let Some(raw) = existing_raw.filter(|r| !r.is_empty()) else {
        return Ok(string_node(value, &quote_toml_string(value, upper_case)));
    };
    let inner = |n: usize| raw.get(n..raw.len().saturating_sub(n)).unwrap_or("");
    if is_basic_string(raw) {
        let content = escape_string_content(value, raw, EscapeMode::SinglelineBasic, upper_case);
        return Ok(string_node(value, &format!("\"{content}\"")));
    }
    if is_literal_string(raw) {
        // Nothing can be escaped in a literal: move up to the multiline kind, or to a basic string.
        return Ok(if can_use_literal_string(value) {
            string_node(value, &format!("'{value}'"))
        } else if can_use_multiline_literal(value) {
            multiline_literal(value, &format!("'''{}'''", inner(1)))
        } else {
            string_node(value, &quote_toml_string(value, upper_case))
        });
    }
    if is_multiline_literal_string(raw) {
        return Ok(if can_use_multiline_literal(value) {
            multiline_literal(value, raw)
        } else {
            multiline_basic(value, &format!("\"\"\"{}\"\"\"", inner(3)), upper_case)
        });
    }
    if is_multiline_basic_string(raw) {
        return Ok(multiline_basic(value, raw, upper_case));
    }
    Err(Error::new(format!("Existing raw string value is not valid: {raw}")))
}

/// TOML drops a newline right after the opening delimiter, so a value that starts with one needs a disposable one.
fn leading_new_line(existing_raw: &str, content: &str) -> &'static str {
    let after = existing_raw.get(3..).unwrap_or("");
    for text in [after, content] {
        if text.starts_with("\r\n") {
            return "\r\n";
        }
        if text.starts_with('\n') {
            return "\n";
        }
    }
    ""
}

/// Whether a line ends in an odd number of backslashes, which continues it.
fn has_line_continuation(text: &str) -> bool {
    text.split(['\n', '\r', '\u{2028}', '\u{2029}'])
        .any(|line| (line.len() - line.trim_end_matches('\\').len()) % 2 == 1)
}

fn multiline_basic(value: &str, existing_raw: &str, upper_case: bool) -> Node {
    let escaped = escape_string_content(value, existing_raw, EscapeMode::MultilineBasic, upper_case);
    let existing = existing_raw.get(3..existing_raw.len().saturating_sub(3)).unwrap_or("");
    let rebuilt =
        if has_line_continuation(existing) { rebuild_line_continuation(existing_raw, &escaped) } else { None };
    let raw = rebuilt.unwrap_or_else(|| format!("\"\"\"{}{escaped}\"\"\"", leading_new_line(existing_raw, &escaped)));
    string_node(value, &raw)
}

fn multiline_literal(value: &str, existing_raw: &str) -> Node {
    string_node(value, &format!("'''{}{value}'''", leading_new_line(existing_raw, value)))
}

pub(crate) fn generate_integer(value: f64) -> Node {
    let raw = number_to_string(value);
    Node::leaf_node(NodeType::Integer, first_line(len16(&raw)), &raw, Leaf::Num(value))
}
pub(crate) fn generate_big_integer(value: &BigInt) -> Node {
    let raw = value.to_string();
    Node::leaf_node(NodeType::Integer, first_line(len16(&raw)), &raw, Leaf::Big(value.clone()))
}

pub(crate) fn generate_float(value: f64, minimum_decimals: i64) -> Node {
    let zeros = |count: i64| "0".repeat(count.max(0) as usize);
    let mut nan_sign = None;
    let raw = if value.is_infinite() {
        if value > 0.0 { "inf".into() } else { "-inf".into() }
    } else if value.is_nan() {
        let negative = is_negative_nan(value);
        nan_sign = negative.then_some('-');
        if negative { "-nan".to_owned() } else { "nan".to_owned() }
    } else if value == 0.0 && value.is_sign_negative() {
        format!("-0.{}", zeros(minimum_decimals.max(1)))
    } else {
        let text = number_to_string(value);
        let (mantissa, exponent) = text.split_at(text.find('e').unwrap_or(text.len()));
        match mantissa.find('.') {
            None => format!("{mantissa}.{}{exponent}", zeros(minimum_decimals.max(1))),
            Some(dot) => {
                let decimals = (mantissa.len() - dot - 1) as i64;
                format!("{mantissa}{}{exponent}", zeros(minimum_decimals - decimals))
            }
        }
    };
    let node = Node::leaf_node(NodeType::Float, first_line(len16(&raw)), &raw, Leaf::Num(value));
    node.nan_sign.set(nan_sign);
    node
}

pub(crate) fn generate_boolean(value: bool) -> Node {
    Node::leaf_node(NodeType::Boolean, first_line(if value { 4 } else { 5 }), "", Leaf::Bool(value))
}

pub(crate) fn generate_date_time(
    value: &TomlDate,
    truncate_zero_time: bool,
    minimum_time_decimals: i64,
) -> Result<Node> {
    // A local time has no date to fall back to.
    let midnight = value.get_time().rem_euclid(86_400_000.0) == 0.0;
    let value = if truncate_zero_time && value.kind() != DateKind::LocalTime && midnight {
        TomlDate::local_date(value.to_iso_string()?.split('T').next().unwrap_or(""))
    } else {
        value.clone()
    };
    let raw = pad_fractional_seconds(&value.to_iso_string()?, minimum_time_decimals);
    Ok(Node::leaf_node(NodeType::DateTime, first_line(len16(&raw)), &raw, Leaf::Date(value)))
}

pub(crate) fn generate_inline_array() -> Node {
    Node::new(NodeType::InlineArray, first_line(2))
}
pub(crate) fn generate_inline_table() -> Node {
    Node::new(NodeType::InlineTable, first_line(2))
}
pub(crate) fn generate_inline_item(item: Node) -> Node {
    let node = Node::new(NodeType::InlineItem, item.loc());
    node.set_item(item);
    node
}
