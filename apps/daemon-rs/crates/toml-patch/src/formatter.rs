//! Port of `formatter.ts`: turns the inline tables of a generated tree into sections and lays out its rows.
use crate::cst::Node;
use crate::generate::{generate_document, generate_table, generate_table_array};
use crate::inline_format::has_structural_multiline_rows;
use crate::location::{pos, span};
use crate::toml_format::TomlFormat;
use crate::writer::{InsertOptions, apply_writes, insert, insert_at, insert_with, remove, shift_node};
use rt_core::Result;
use std::collections::HashMap;

/// Whether an inline array ends in a trailing comma.
pub(crate) fn array_had_trailing_commas(node: &Node) -> bool {
    node.is_inline_array() && node.last_item().is_some_and(|i| i.comma.get())
}
pub(crate) fn table_had_trailing_commas(node: &Node) -> bool {
    node.is_inline_table() && node.last_item().is_some_and(|i| i.comma.get())
}

/// Moves top-level inline tables, and arrays of them, to `[table]` and `[[array]]` sections.
pub(crate) fn format_top_level(document: &Node, format: &TomlFormat) -> Result<()> {
    let start = i64::from(format.inline_table_start);
    if start == 0 {
        return Ok(());
    }
    let to_move: Vec<Node> = document
        .items()
        .into_iter()
        .filter(|item| {
            if !item.is_kv() || calculate_table_depth(&item.path()) >= start {
                return false;
            }
            let value = item.v();
            value.is_inline_table()
                || value.is_inline_array()
                    && value.len() > 0
                    && value.items_ref().iter().all(|i| i.it().is_inline_table())
        })
        .collect();
    let upper_case = format.escape_sequence_upper_case;
    for node in to_move {
        remove(document, document, &node, None)?;
        if node.v().is_inline_table() {
            if node.v().len() == 0 {
                insert(document, document, &generate_table(&node.path(), true))?;
            } else {
                insert(document, document, &format_table(&node, format.bracket_spacing, upper_case)?)?;
            }
        } else {
            for table_array in format_table_array(&node, format.bracket_spacing, upper_case)? {
                insert(document, document, &table_array)?;
            }
        }
    }
    apply_writes(document);
    Ok(())
}

/// Inserts the key-values of an inline table into a section.
fn move_rows(root: &Node, section: &Node, inline_table: &Node) -> Result<()> {
    for item in inline_table.items() {
        insert_with(root, section, &item.it(), InsertOptions { first_line_only: true, ..Default::default() })?;
    }
    Ok(())
}

pub(crate) fn format_table(key_value: &Node, bracket_spacing: bool, upper_case: bool) -> Result<Node> {
    let table = generate_table(&key_value.path(), upper_case);
    table.stringify_root.set(true);
    move_rows(&table, &table, &key_value.v())?;
    apply_writes(&table);
    normalize_generated_inline_rows(&table, 1, bracket_spacing)?;
    Ok(table)
}

pub(crate) fn format_table_array(key_value: &Node, bracket_spacing: bool, upper_case: bool) -> Result<Vec<Node>> {
    let root = generate_document();
    root.stringify_root.set(true);
    for item in key_value.v().items() {
        let table_array = generate_table_array(&key_value.path(), upper_case);
        insert(&root, &root, &table_array)?;
        move_rows(&root, &table_array, &item.it())?;
    }
    apply_writes(&root);
    for item in root.items() {
        normalize_generated_inline_rows(&item, 1, bracket_spacing)?;
    }
    Ok(root.items())
}

/// One item per row, judged by the physical rows when the container carries no layout decision.
fn is_multiline_inline_container(container: &Node) -> bool {
    container.layout.get().unwrap_or_else(|| has_structural_multiline_rows(container))
}

/// Lines up the rows and closing bracket of a generated inline container with the key (or array element) that owns
/// it: rows at `anchor_column + indent_width`, the bracket at `anchor_column`, nested containers from their own row.
/// Returns whether an end position moved.
pub(crate) fn normalize_inline_container_rows(
    container: &Node,
    anchor_column: i64,
    indent_width: i64,
    bracket_spacing: bool,
) -> Result<bool> {
    let multiline = is_multiline_inline_container(container);
    let mut end_changed = false;
    // Rows without a key keep a minimum indent of two columns.
    let element_indent = indent_width.max(2);
    if multiline {
        for item in container.items() {
            shift_node(&item, span(0, anchor_column + indent_width - item.start().column))?;
            if !item.is_inline_item() {
                continue;
            }
            let inner = item.it();
            if inner.is_inline() {
                if normalize_inline_container_rows(&inner, inner.start().column, element_indent, bracket_spacing)? {
                    item.set_end(inner.end());
                }
            } else if inner.is_kv() && inner.v().is_inline() {
                let value = inner.v();
                if normalize_inline_container_rows(&value, inner.start().column, indent_width, bracket_spacing)? {
                    inner.set_end(value.end());
                    item.set_end(value.end());
                }
            }
        }
        container.lm().end.column = anchor_column + 1;
        // The enclosing item has to follow this bracket.
        end_changed = true;
    }

    for item in container.items() {
        if !item.is_inline_item() {
            continue;
        }
        let inner = item.it();
        if inner.is_inline() {
            if normalize_inline_container_rows(&inner, inner.start().column, element_indent, bracket_spacing)? {
                item.set_end(inner.end());
                end_changed = true;
            }
        } else if inner.is_kv() && inner.v().is_inline() {
            let value = inner.v();
            let anchor = inner.start().column;
            let value_multiline = is_multiline_inline_container(&value);
            if normalize_inline_container_rows(&value, anchor, indent_width, bracket_spacing)? {
                // A compact value closes right after its last item, a multi-line one level with its key.
                if value_multiline {
                    value.lm().end.column = anchor + 1;
                }
                inner.set_end(value.end());
                item.set_end(value.end());
                end_changed = true;
            }
        }
    }
    // A container that grew pushes along the siblings that share its last row.
    let comma_space = container.comma_space.get().unwrap_or(2);
    for pair in container.items().windows(2) {
        let (end, start) = (pair[0].end(), pair[1].start());
        if end.line == start.line {
            let target = end.column + if pair[0].comma.get() { comma_space } else { 1 };
            shift_node(&pair[1], span(0, target - start.column))?;
        }
    }
    if let Some(last) = container.last_item().filter(|_| end_changed && !multiline) {
        let end = last.end();
        container.set_end(pos(
            end.line,
            end.column + i64::from(last.comma.get()) + if bracket_spacing { 2 } else { 1 },
        ));
    }
    Ok(end_changed)
}

/// Normalizes the inline values of a section's rows, or of one root key-value.
pub(crate) fn normalize_generated_inline_rows(block: &Node, indent_width: i64, bracket_spacing: bool) -> Result<()> {
    let rows = if block.is_kv() { vec![block.clone()] } else { block.items() };
    for item in rows {
        if item.is_kv() && item.v().is_inline() {
            normalize_inline_container_rows(&item.v(), item.start().column, indent_width, bracket_spacing)?;
        }
    }
    Ok(())
}

/// Lays out the tables generated inside the arrays of `container`.
pub(crate) fn normalize_generated_inline_container_rows(container: &Node, indent_width: i64) -> Result<()> {
    fn normalize(current: &Node, this_too: bool, indent_width: i64) -> Result<()> {
        if this_too {
            current.range.set(None);
            if current.layout.get() == Some(true) || has_structural_multiline_rows(current) {
                let start = current.start().column;
                for item in current.items() {
                    shift_node(&item, span(0, start + indent_width - item.start().column))?;
                }
                current.lm().end.column = start + 1;
            }
        }
        for item in current.items() {
            if !item.is_inline_item() {
                continue;
            }
            let inner = item.it();
            if inner.is_inline() {
                normalize(&inner, current.is_inline_array() && inner.is_inline_table(), indent_width)?;
            } else if inner.is_kv() && inner.v().is_inline() {
                normalize(&inner.v(), false, indent_width)?;
            }
        }
        Ok(())
    }
    normalize(container, false, indent_width)
}

/// A section ends where its remaining content does.
pub(crate) fn post_inline_item_removal_adjustment(table: &Node) {
    table.set_end(table.last_item().unwrap_or_else(|| table.k()).end());
}

/// 0 for `[table]`, 1 for `[table.nested]`, …
pub(crate) fn calculate_table_depth(key: &[String]) -> i64 {
    key.len().saturating_sub(1) as i64
}

/// Extracts the nested inline tables shallower than `inline_table_start` into sections of their own.
pub(crate) fn format_nested_tables_multiline(document: &Node, format: &TomlFormat) -> Result<()> {
    if format.inline_table_start == 0 {
        return Ok(());
    }
    let start = i64::from(format.inline_table_start);
    // Extracted tables with the section they came from, parents before children.
    let mut additional: Vec<(Node, Node)> = Vec::new();
    let mut i = 0;
    while let Some(item) = document.at(i) {
        if item.is_kv() && item.v().is_inline_table() {
            if calculate_table_depth(&item.path()) < start {
                let table = format_table(&item, format.bracket_spacing, format.escape_sequence_upper_case)?;
                remove(document, document, &item, None)?;
                insert(document, document, &table)?;
                process_table_for_nested_inlines(&table, &mut additional, format)?;
            }
        } else if item.is_section() {
            process_table_for_nested_inlines(&item, &mut additional, format)?;
        }
        i += 1;
    }
    // Right after its parent and before the parent's next sibling: at the end of the document a sub-table of an
    // earlier `[[entry]]` would belong to the last one.
    let mut inserted_after: HashMap<u64, usize> = HashMap::new();
    for (table, parent) in additional {
        let offset = inserted_after.entry(parent.id).or_insert(0);
        *offset += 1;
        let index = document.index_of(&parent).map_or(*offset - 1, |i| i + *offset);
        insert_at(document, document, &table, index)?;
    }
    apply_writes(document);
    Ok(())
}

fn process_table_for_nested_inlines(table: &Node, additional: &mut Vec<(Node, Node)>, format: &TomlFormat) -> Result<()> {
    let mut to_extract: Vec<(Node, Vec<String>)> = Vec::new();
    for item in table.items() {
        if item.is_kv() && item.v().is_inline_table() {
            let key: Vec<String> = table.path().iter().chain(item.path().iter()).cloned().collect();
            if calculate_table_depth(&key) < i64::from(format.inline_table_start) {
                to_extract.push((item, key));
            }
        }
    }
    let any = !to_extract.is_empty();
    for (item, key) in to_extract {
        let separate = generate_table(&key, format.escape_sequence_upper_case);
        separate.stringify_root.set(true);
        for inline_item in item.v().items() {
            insert(&separate, &separate, &inline_item.it())?;
        }
        apply_writes(&separate);
        remove(table, table, &item, None)?;
        post_inline_item_removal_adjustment(table);
        additional.push((separate.clone(), table.clone()));
        process_table_for_nested_inlines(&separate, additional, format)?;
    }
    if any {
        apply_writes(table);
    }
    Ok(())
}

/// No leading blank lines, and never more than one between blocks.
pub(crate) fn format_empty_lines(document: &Node) -> Result<()> {
    let mut shift = 0;
    let mut previous = 0;
    for item in document.items() {
        let line = item.start().line;
        if previous == 0 && line > 1 {
            shift = 1 - line;
        } else if line + shift > previous + 2 {
            shift += previous + 2 - (line + shift);
        }
        shift_node(&item, span(shift, 0))?;
        previous = item.end().line;
    }
    Ok(())
}
