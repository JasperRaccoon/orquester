//! Port of `parse-js.ts`: plain data to a syntax tree.
use crate::cst::Node;
use crate::formatter::{
    format_empty_lines, format_nested_tables_multiline, format_top_level, normalize_generated_inline_rows,
};
use crate::generate::{
    generate_big_integer, generate_boolean, generate_date_time, generate_document, generate_float,
    generate_inline_array, generate_inline_item, generate_inline_table, generate_integer, generate_key_value,
    generate_string,
};
use crate::inline_format::{resolve_inline_container_layout, set_inline_container_layout};
use crate::inline_layout::prepare_inserted_nested_inline_container;
use crate::location::{pos, span};
use crate::parse_toml::{MAX_DEPTH, too_deep};
use crate::toml_format::{MultilineContainerMode, TomlFormat};
use crate::utils::is_integer;
use crate::value::{TomlTable, TomlValue};
use crate::writer::{apply_bracket_spacing, apply_trailing_comma, apply_writes, insert, shift_node};
use rt_core::{Error, Result};

pub(crate) fn parse_js(value: &TomlTable, format: &TomlFormat) -> Result<Node> {
    parse_js_at(value, format, 0, false)
}

/// `depth` and `parent_is_multiline` place the value inside an existing document.
pub(crate) fn parse_js_at(
    value: &TomlTable,
    format: &TomlFormat,
    depth: i64,
    parent_is_multiline: bool,
) -> Result<Node> {
    let document = generate_document();
    // No comments and no removals: the writer can skip its bookkeeping for edits.
    document.stringify_root.set(true);
    document.root_indent_width.set(Some(format.indent_width));
    for (key, value) in value {
        insert(&document, &document, &walk_entry(key, value, format, depth, parent_is_multiline)?)?;
    }
    apply_writes(&document);

    format_top_level(&document, format)?;
    if format.inline_table_start > 1 {
        format_nested_tables_multiline(&document, format)?;
    }
    if format.multiline_table != MultilineContainerMode::Auto || format.multiline_array != MultilineContainerMode::Auto
    {
        for item in document.items() {
            if item.is_section() || item.is_kv() && item.v().is_inline() {
                normalize_generated_inline_rows(&item, format.indent_width, format.bracket_spacing)?;
            }
        }
    }
    format_empty_lines(&document)?;
    Ok(document)
}

fn walk_entry(
    key: &str,
    value: &TomlValue,
    format: &TomlFormat,
    depth: i64,
    parent_is_multiline: bool,
) -> Result<Node> {
    let value = walk_value(value, format, depth, parent_is_multiline)?;
    generate_key_value(&[key.to_owned()], value, depth > 0 && !parent_is_multiline, format.escape_sequence_upper_case)
}

fn append_compact_inline_item(parent: &Node, child: &Node, format: &TomlFormat) -> Result<()> {
    let bracket = if format.bracket_spacing { 2 } else { 1 };
    let start = match parent.last_item() {
        Some(previous) => {
            previous.comma.set(true);
            pos(previous.end().line, previous.end().column + 2)
        }
        None => pos(parent.start().line, parent.start().column + bracket),
    };
    let at = child.start();
    shift_node(child, span(start.line - at.line, start.column - at.column))?;
    parent.items_mut().push(child.clone());
    child.comma.set(false);
    parent.set_end(pos(child.end().line, child.end().column + bracket));
    Ok(())
}

fn walk_value(value: &TomlValue, format: &TomlFormat, depth: i64, parent_is_multiline: bool) -> Result<Node> {
    if depth > MAX_DEPTH as i64 {
        return Err(too_deep());
    }
    let minimum = format.minimum_decimals;
    match value {
        TomlValue::Null => Err(Error::new("\"null\" values are not supported")),
        TomlValue::String(text) => generate_string(text, None, format.escape_sequence_upper_case),
        TomlValue::BigInt(big) => Ok(generate_big_integer(big)),
        TomlValue::Number(n) if is_integer(*n) && minimum <= 0 => Ok(generate_integer(*n)),
        TomlValue::Number(n) if is_integer(*n) => Ok(generate_float(*n, minimum)),
        TomlValue::Number(n) => Ok(generate_float(*n, minimum.max(1))),
        TomlValue::Bool(flag) => Ok(generate_boolean(*flag)),
        TomlValue::Date(date) => {
            generate_date_time(date, format.truncate_zero_time_in_dates, format.minimum_time_decimals)
        }
        TomlValue::Array(items) => {
            let array = generate_inline_array();
            let multiline = !(items.is_empty() && depth > 0)
                && resolve_inline_container_layout(true, depth, parent_is_multiline, format);
            begin_container(&array, multiline, format);
            for element in items {
                let item = generate_inline_item(walk_value(element, format, depth + 1, multiline)?);
                if multiline {
                    prepare_inserted_nested_inline_container(&array, &item, format.indent_width)?;
                }
                add_item(&array, &item, multiline, format)?;
            }
            finish_container(&array, multiline, format);
            Ok(array)
        }
        TomlValue::Table(entries) => {
            let table = generate_inline_table();
            let multiline = !(entries.is_empty() && depth > 0)
                && resolve_inline_container_layout(false, depth, parent_is_multiline, format);
            begin_container(&table, multiline, format);
            for (key, value) in entries {
                let item = generate_inline_item(walk_entry(key, value, format, depth + 1, multiline)?);
                add_item(&table, &item, multiline, format)?;
            }
            finish_container(&table, multiline, format);
            Ok(table)
        }
    }
}

fn begin_container(container: &Node, multiline: bool, format: &TomlFormat) {
    set_inline_container_layout(container, multiline);
    container.root_indent_width.set(Some(format.indent_width));
    container.stringify_root.set(true);
}

fn add_item(container: &Node, item: &Node, multiline: bool, format: &TomlFormat) -> Result<()> {
    if multiline { insert(container, container, item) } else { append_compact_inline_item(container, item, format) }
}

fn finish_container(container: &Node, multiline: bool, format: &TomlFormat) {
    if multiline {
        apply_bracket_spacing(container, container, format.bracket_spacing);
        apply_trailing_comma(container, container, format.trailing_comma);
        apply_writes(container);
    } else if let Some(last) = container.last_item().filter(|_| format.trailing_comma) {
        last.comma.set(true);
        container.lm().end.column += 1;
    }
}
