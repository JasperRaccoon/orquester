//! Port of `comment-alignment.ts`: keeps trailing comments that were written in one column in one column.
use crate::cst::Node;
use crate::js::{len16, slice16, trim_end};
use crate::location::{get_span, pos};
use crate::toml_format::TomlFormat;
use std::borrow::Cow;
use std::collections::HashSet;

/// The first comment starting on the line the item at `index` ends on.
fn attached_inline_comment(items: &[Node], index: usize) -> Option<Node> {
    let line = items.get(index)?.end().line;
    for candidate in items.iter().skip(index + 1) {
        if candidate.is_comment() {
            if candidate.start().line == line {
                return Some(candidate.clone());
            }
        } else if candidate.start().line > line {
            return None;
        }
    }
    None
}

/// The nearest rows above and below that are not comments.
fn neighbor_rows(items: &[Node], index: usize) -> impl Iterator<Item = usize> {
    let above = items.iter().take(index).rposition(|i| !i.is_comment());
    let below = items.iter().skip(index + 1).position(|i| !i.is_comment()).map(|i| i + index + 1);
    above.into_iter().chain(below)
}

fn shift_columns(comment: &Node, columns: i64) {
    let mut loc = comment.lm();
    loc.start.column += columns;
    loc.end.column += columns;
}

/// Moves the comment so that, once the row changed by `delta_columns`, it is still at `target_column`; a widened row
/// never pulls it into its own code (the normalization pass realigns the neighbours instead).
fn adjust_comment_column(comment: &Node, target_column: i64, delta_columns: i64) {
    if comment.original_comment_column.get().is_none() {
        comment.original_comment_column.set(Some(comment.start().column));
    }
    let shifted = comment.start().column + delta_columns;
    shift_columns(comment, target_column.max(shifted) - shifted);
}

/// The row's comment, and the column it shares with the row directly above or below.
fn aligned_comment(container: &Node, row: &Node) -> Option<(Node, Option<i64>)> {
    if !container.has_items() {
        return None;
    }
    let items = container.items();
    let index = container.index_of(row)?;
    let comment = attached_inline_comment(&items, index)?;
    let at = comment.start();
    let aligned = neighbor_rows(&items, index).filter_map(|i| attached_inline_comment(&items, i)).any(|neighbor| {
        let neighbor = neighbor.start();
        (neighbor.line - at.line).abs() == 1 && neighbor.column == at.column
    });
    Some((comment, aligned.then_some(at.column)))
}

/// Keeps an aligned trailing comment in place when the row's single-line value is replaced by another one.
pub(crate) fn preserve_aligned_inline_comment_column(
    container: &Node,
    row: &Node,
    existing: &Node,
    replacement: &Node,
) {
    if let Some((comment, Some(column))) = aligned_comment(container, row)
        && !existing.is_multiline()
        && !replacement.is_multiline()
    {
        let delta = get_span(replacement.loc()).columns - get_span(existing.loc()).columns;
        adjust_comment_column(&comment, column, delta);
    }
}

/// The same when content was inserted inside the row's value, widening it by `delta_columns`.
pub(crate) fn preserve_aligned_inline_comment_for_delta(container: &Node, row: &Node, delta_columns: i64) {
    if let Some((comment, Some(column))) = aligned_comment(container, row) {
        adjust_comment_column(&comment, column, delta_columns);
    }
}

/// Records the column and gap of the row's comment before its inline table is edited, for the normalization pass.
pub(crate) fn record_inline_table_comment_delta(container: &Node, row: &Node, delta_columns: i64) {
    if delta_columns == 0 {
        return;
    }
    if let Some((comment, _)) = aligned_comment(container, row) {
        comment.original_comment_column.set(Some(comment.start().column));
        comment.reserved_comment_spacing.set(Some(comment.start().column - row.end().column));
    }
}

/// How many columns inserting `child` at `index` adds to the row of an inline container.
pub(crate) fn inline_insert_column_delta(parent: &Node, child: &Node, index: Option<usize>) -> i64 {
    if !parent.is_inline() {
        return 0;
    }
    let comma_before = index.is_some_and(|i| i > 0);
    let comma_after = index.is_some_and(|i| i < parent.len());
    let trailing_comma = child.is_inline_item() && child.comma.get();
    // An item appended with a trailing comma follows one whose comma is already counted.
    let counted = comma_before && index == Some(parent.len());
    get_span(child.loc()).columns
        + if comma_before || comma_after { 2 } else { 0 }
        + if trailing_comma { i64::from(!counted) } else { 0 }
}

fn collect(node: &Node, comments: &mut Vec<Node>, inline_table_lines: &mut HashSet<i64>) {
    for item in node.items() {
        if item.is_comment() {
            comments.push(item);
        } else if item.is_kv() {
            if item.v().is_inline_table() && !item.is_multiline() {
                inline_table_lines.insert(item.end().line);
            }
        } else if item.is_section() {
            collect(&item, comments, inline_table_lines);
        }
    }
}

/// Grows the end of the document and its sections to cover their children.
fn recompute_container_ends(node: &Node) {
    let mut end = node.end();
    let mut cover = |n: &Node| {
        if (n.end().line, n.end().column) > (end.line, end.column) {
            end = n.end();
        }
    };
    if node.is_section() {
        cover(&node.k());
    }
    for item in node.items() {
        if item.is_section() {
            recompute_container_ends(&item);
        }
        cover(&item);
    }
    node.set_end(end);
}

/// The code before the comment on its line, and the column the comment starts at.
fn split_at_comment<'a>(lines: &'a [Cow<'_, str>], comment: &Node) -> (Cow<'a, str>, i64) {
    let line: &str = usize::try_from(comment.start().line - 1).ok().and_then(|i| lines.get(i)).map_or("", |l| l);
    match line.rfind(&*comment.raw()) {
        Some(at) => (Cow::Borrowed(&line[..at]), len16(&line[..at])),
        None => {
            let column = comment.start().column;
            (Cow::Owned(slice16(line, 0, column)), column)
        }
    }
}

/// Realigns, in the written text, consecutive lines whose comments were padded (two or more spaces before the `#`).
pub(crate) fn normalize_inline_comment_alignment(document: &Node, toml: String, format: &TomlFormat) -> String {
    let new_line = format.new_line.as_str();
    let mut body = toml.as_str();
    while let Some(rest) = body.strip_suffix('\n') {
        body = rest.strip_suffix('\r').unwrap_or(rest);
    }
    let trailing = &toml[body.len()..];
    let mut lines: Vec<Cow<str>> =
        if body.is_empty() { Vec::new() } else { body.split(new_line).map(Cow::Borrowed).collect() };

    let mut comments = Vec::new();
    let mut inline_table_lines = HashSet::new();
    collect(document, &mut comments, &mut inline_table_lines);
    comments.retain(|comment| {
        let (before, _) = split_at_comment(&lines, comment);
        let code = trim_end(&before);
        !code.is_empty() && before[code.len()..].chars().nth(1).is_some()
    });
    comments.sort_by_key(|c| c.start().line);

    let mut groups: Vec<Vec<Node>> = Vec::new();
    for comment in comments {
        match groups.last_mut() {
            Some(group) if group.last().is_some_and(|p| p.start().line + 1 == comment.start().line) => {
                group.push(comment)
            }
            _ => groups.push(vec![comment]),
        }
    }

    for group in groups.iter().filter(|g| g.len() > 1) {
        let baseline = |c: &Node| c.original_comment_column.get().unwrap_or(c.start().column);
        // The most common original column; the first one seen among equals, and the first comment's when all differ.
        let mut target = baseline(&group[0]);
        let mut counts: Vec<(i64, usize)> = Vec::new();
        for comment in group {
            let column = baseline(comment);
            match counts.iter_mut().find(|(c, _)| *c == column) {
                Some((_, n)) => *n += 1,
                None => counts.push((column, 1)),
            }
        }
        let mut highest = 1;
        for (column, count) in counts {
            if count > highest {
                highest = count;
                target = column;
            }
        }

        // Code width and gap of each row.
        let rows: Vec<(i64, i64)> = group
            .iter()
            .map(|comment| {
                let (before, column) = split_at_comment(&lines, comment);
                let width = len16(trim_end(&before));
                (width, (column - width).max(1))
            })
            .collect();
        let widest = rows.iter().map(|r| r.0).max().unwrap_or(0);
        let mut gap = rows.iter().map(|r| r.1).min().unwrap_or(1);
        // Rows whose inline table was edited count with the gap they had before.
        if group.iter().any(|c| c.reserved_comment_spacing.get().is_some())
            && group.iter().any(|c| !inline_table_lines.contains(&c.start().line))
        {
            let reserved = group.iter().zip(&rows).map(|(c, row)| match c.reserved_comment_spacing.get() {
                Some(0) => 1,
                Some(spacing) => spacing,
                None => row.1,
            });
            gap = gap.min(reserved.min().unwrap_or(gap));
        }
        if target < widest + 1 {
            target = target.max(widest + gap);
        }

        for comment in group {
            let raw = comment.raw();
            let (code, width, column) = {
                let (before, column) = split_at_comment(&lines, comment);
                let code = trim_end(&before);
                (code.to_owned(), len16(code), column)
            };
            let actual = target.max(width + 1);
            if column != actual
                && let Ok(index) = usize::try_from(comment.start().line - 1)
            {
                if index >= lines.len() {
                    lines.resize(index + 1, Cow::Borrowed(""));
                }
                let padding = " ".repeat((actual - width).max(0) as usize);
                lines[index] = Cow::Owned(format!("{code}{padding}{raw}"));
            }
            if comment.start().column != actual {
                let loc = comment.loc();
                comment.set_start(pos(loc.start.line, actual));
                comment.set_end(pos(loc.end.line, actual + len16(&raw)));
            }
        }
    }

    recompute_container_ends(document);
    lines.join(new_line) + trailing
}
