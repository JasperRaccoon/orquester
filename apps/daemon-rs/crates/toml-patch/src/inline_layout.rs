//! Port of `inline-layout.ts`: positions generated nested inline containers like their siblings.
use crate::cst::Node;
use crate::inline_format::has_structural_multiline_rows;
use crate::location::{Location, pos, span};
use crate::writer::shift_node;
use rt_core::Result;

fn has_one_item_per_line(container: &Node) -> bool {
    let loc = container.loc();
    container.len() > 0 && loc.end.line - loc.start.line + 1 > container.len() as i64
}

/// Lays a new nested container out like the first multi-line sibling of its kind.
pub(crate) fn prepare_inserted_nested_inline_container(parent: &Node, child: &Node, indent_width: i64) -> Result<()> {
    if !child.is_inline_item() || !child.it().is_inline() || !has_one_item_per_line(parent) {
        return Ok(());
    }
    let container = child.it();
    let template = parent
        .items()
        .into_iter()
        .filter(Node::has_item)
        .map(|item| item.it())
        .find(|item| item.is_inline() && item.ty() == container.ty() && has_one_item_per_line(item));
    let Some(template) = template else { return Ok(()) };
    let outer = template.loc();
    let (row_indent, first_row) = template
        .at(0)
        .map_or((indent_width, 1), |i| (i.start().column - outer.start.column, i.start().line - outer.start.line));
    let closing_rows = template.last_item().map_or(1, |i| outer.end.line - i.end().line);
    let start = container.start();

    let mut next_line = start.line + first_row;
    for item in container.items() {
        let at = item.start();
        shift_node(&item, span(next_line - at.line, start.column + row_indent - at.column))?;
        next_line = item.end().line + 1;
    }
    container.set_end(pos(next_line - 1 + closing_rows, outer.end.column));
    container.positioned.set(true);
    child.set_loc(Location { start: container.start(), end: container.end() });
    Ok(())
}

pub(crate) fn position_generated_nested_inline_tables(container: &Node, indent_width: i64) -> Result<()> {
    fn visit(current: &Node, indent_width: i64) -> Result<bool> {
        let mut changed = false;
        for item in current.items() {
            if !item.is_inline_item() || !item.it().is_inline() {
                continue;
            }
            let child = item.it();
            if child.is_inline_table() && has_structural_multiline_rows(&child) {
                item.range.set(None);
                child.range.set(None);
                let start_column = child.start().column;
                let row_column = start_column + indent_width.max(2);
                for row in child.items() {
                    shift_node(&row, span(0, row_column - row.start().column))?;
                }
                child.lm().end.column = start_column + 1;
                child.generated_nested_table.set(true);
                child.positioned.set(true);
                changed = true;
                current.generated_nested_table_host.set(true);

                item.comma.set(true);
                let end = child.end();
                item.set_end(end);
                current.set_end(pos(end.line, end.column + 2));
            }
            if child.is_inline_array() && visit(&child, indent_width)? {
                child.range.set(None);
                item.range.set(None);
                item.set_end(child.end());
                changed = true;
                current.generated_nested_table_host.set(true);
            }
        }
        if changed {
            let gap = |item: &Node| if item.comma.get() { 2 } else { 1 };
            for pair in current.items().windows(2) {
                let (end, start) = (pair[0].end(), pair[1].start());
                if end.line == start.line {
                    shift_node(&pair[1], span(0, end.column + gap(&pair[0]) - start.column))?;
                }
            }
            if let Some(last) = current.last_item() {
                let end = last.end();
                current.set_end(pos(current.end().line.max(end.line), end.column + gap(&last)));
            }
        }
        Ok(changed)
    }
    visit(container, indent_width).map(|_| ())
}
