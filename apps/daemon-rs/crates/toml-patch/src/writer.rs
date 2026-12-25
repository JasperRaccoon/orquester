//! Port of `writer.ts`: edits the tree. An edit records line/column offsets on nodes (applied on entering or leaving
//! them) and `apply_writes` folds them into every position that follows.
use crate::cst::{Node, NodeType};
use crate::cst_source::{mark_mutation, mark_tree_dirty};
use crate::location::{Location, Span, get_span, pos, span};
use rt_core::{Error, Result};
use std::collections::HashMap;

pub(crate) const DEFAULT_INDENT_WIDTH: i64 = 2;

pub(crate) fn exit_offset(root: &Node, node: &Node) -> Option<Span> {
    root.exit_offsets.borrow().get(&node.id).copied()
}
pub(crate) fn set_exit(root: &Node, node: &Node, offset: Span) {
    root.exit_offsets.borrow_mut().insert(node.id, offset);
}
/// Cancels what `node` carries, if anything.
pub(crate) fn zero_exit_offset(root: &Node, node: &Node) {
    if let Some(offset) = root.exit_offsets.borrow_mut().get_mut(&node.id) {
        *offset = span(0, 0);
    }
}
pub(crate) fn enter_offset(root: &Node, node: &Node) -> Option<Span> {
    root.enter_offsets.borrow().get(&node.id).copied()
}
/// Adds to what `node` already carries.
pub(crate) fn add_exit_offset(root: &Node, node: &Node, offset: Span) {
    let previous = exit_offset(root, node).unwrap_or(span(0, 0));
    set_exit(root, node, span(offset.lines + previous.lines, offset.columns + previous.columns));
}
fn add_enter_offset(root: &Node, node: &Node, offset: Span) {
    let previous = enter_offset(root, node).unwrap_or(span(0, 0));
    root.enter_offsets
        .borrow_mut()
        .insert(node.id, span(offset.lines + previous.lines, offset.columns + previous.columns));
}

/// Marks a root so the next `apply_writes` walk actually processes it.
pub(crate) fn mark_dirty(root: &Node) {
    mark_tree_dirty(root);
    root.dirty_root.set(true);
}

fn index_in(parent: &Node, node: &Node) -> Result<usize> {
    parent.index_of(node).ok_or_else(|| Error::new("Item not found in parent for replace"))
}

/// Puts `replacement` where `existing` is.
pub(crate) fn replace(root: &Node, parent: &Node, existing: &Node, replacement: &Node) -> Result<()> {
    if parent.has_items() {
        let index = index_in(parent, existing)?;
        parent.items_mut()[index] = replacement.clone();
    } else if parent.is_kv() && parent.v().is_inline_table() && !existing.is_inline_table() {
        // An item of the inline table: replacing the whole table has the same parent.
        let table = parent.v();
        let index = index_in(&table, existing)?;
        table.items_mut()[index] = replacement.clone();
    } else if parent.has_item() {
        parent.set_item(replacement.clone());
    } else if parent.is_kv() {
        if parent.k() == *existing {
            parent.set_key(replacement.clone());
        } else {
            parent.set_value(replacement.clone());
        }
    } else {
        return Err(Error::new(format!("Unsupported parent type \"{}\" for replace", parent.ty().as_str())));
    }

    let (from, to) = (replacement.start(), existing.start());
    shift_node(replacement, span(to.line - from.line, to.column - from.column))?;

    let old = get_span(existing.loc());
    let new = get_span(replacement.loc());
    let pending = exit_offset(root, existing).unwrap_or(span(0, 0));
    set_exit(
        root,
        replacement,
        span(new.lines - old.lines + pending.lines, new.columns - old.columns + pending.columns),
    );
    if !root.stringify_root.get() {
        mark_mutation(root, parent, Some(replacement));
    }
    root.dirty_root.set(true);
    Ok(())
}

#[derive(Default)]
pub(crate) struct InsertOptions<'a> {
    /// Defaults to the end.
    pub index: Option<usize>,
    /// Inline spacing even for a document-level insert.
    pub force_inline: bool,
    /// The container whose items hold the comments hoisted out of the edited inline value; the root by default.
    pub host: Option<&'a Node>,
    pub leading_lines: Option<i64>,
    pub first_line_only: bool,
}

pub(crate) fn insert(root: &Node, parent: &Node, child: &Node) -> Result<()> {
    insert_with(root, parent, child, InsertOptions::default())
}
pub(crate) fn insert_at(root: &Node, parent: &Node, child: &Node, index: usize) -> Result<()> {
    insert_with(root, parent, child, InsertOptions { index: Some(index), ..Default::default() })
}

pub(crate) fn insert_with(root: &Node, parent: &Node, child: &Node, options: InsertOptions<'_>) -> Result<()> {
    if !parent.has_items() {
        return Err(Error::new(format!("Unsupported parent type \"{}\" for insert", parent.ty().as_str())));
    }
    let index = options.index.unwrap_or_else(|| parent.len());
    let (shift, mut offset) = if parent.is_inline() {
        insert_inline(parent, child, index, root.root_indent_width.get().unwrap_or(DEFAULT_INDENT_WIDTH))?
    } else if options.force_inline && parent.is_document() {
        // Inline spacing for a block item of the document.
        let positioning = calculate_inline_positioning(parent, child, index, &Positioning::default());
        splice_in(parent, index, child);
        positioning
    } else {
        insert_on_new_line(root, parent, child, index, options.leading_lines)?
    };
    shift_node_with(child, shift, options.first_line_only, false)?;

    // The child is placed relative to the previous item, so that item's pending offset moves to the child.
    let previous = index.checked_sub(1).and_then(|i| parent.at(i));
    if let Some(moved) = previous.and_then(|p| root.exit_offsets.borrow_mut().remove(&p.id)) {
        offset = span(offset.lines + moved.lines, offset.columns + moved.columns);
    }

    // Comments inside a multi-line inline container live in the enclosing host, where the child's exit offset would
    // also shift the ones above the insertion: pre-compensate those.
    if parent.is_inline()
        && offset.lines != 0
        && root != parent
        && let Some(host) = options.host.or(root.has_items().then_some(root))
    {
        let line = child.start().line;
        let container = enclosing_inline_value(parent, host).loc();
        for item in host.items() {
            let at = item.start().line;
            if item.is_comment() && at >= container.start.line && at <= container.end.line && at < line {
                shift_lines(&item, -offset.lines);
            }
        }
    }

    set_exit(root, child, offset);
    if !root.stringify_root.get() {
        mark_mutation(root, parent, Some(child));
    }
    root.dirty_root.set(true);
    Ok(())
}

fn shift_lines(node: &Node, lines: i64) {
    let mut loc = node.lm();
    loc.start.line += lines;
    loc.end.line += lines;
}

/// `items.splice(index, 0, child)`.
fn splice_in(parent: &Node, index: usize, child: &Node) {
    let mut items = parent.items_mut();
    let index = index.min(items.len());
    items.insert(index, child.clone());
}

fn contains(node: &Node, target: &Node) -> bool {
    node == target
        || node.items_ref().iter().any(|n| contains(n, target))
        || node.item().is_some_and(|n| contains(&n, target))
        || node.value().is_some_and(|n| contains(&n, target))
}

/// The key's whole inline value that holds `parent`, so comments of sibling keys stay out of a compensation.
fn enclosing_inline_value(parent: &Node, host: &Node) -> Node {
    host.items_ref()
        .iter()
        .filter(|item| item.is_kv())
        .map(Node::v)
        .find(|value| value.is_inline() && contains(value, parent))
        .unwrap_or_else(|| parent.clone())
}

fn insert_on_new_line(
    root: &Node,
    parent: &Node,
    child: &Node,
    index: usize,
    leading_lines: Option<i64>,
) -> Result<(Span, Span)> {
    if !child.is_block() {
        return Err(Error::new(format!("Incompatible child type \"{}\"", child.ty().as_str())));
    }
    let stringify = root.stringify_root.get();
    let previous = index.checked_sub(1).and_then(|i| parent.at(i));
    let use_first_line = parent.is_document() && parent.len() == 0;
    // The item lands at line 1 and everything else moves down to make room.
    let prepend_to_document = parent.is_document() && !use_first_line && previous.is_none();
    splice_in(parent, index, child);

    // A comment extracted from an inline value follows its key-value in the items but sits inside it physically:
    // anchor on the furthest end among the preceding items.
    let furthest = previous.as_ref().map(|previous| {
        let items = parent.items_ref();
        let before = &items[..index.min(items.len())];
        if stringify || !before.iter().any(Node::is_comment) {
            return previous.clone();
        }
        let mut best = &before[0];
        for item in before {
            if (item.end().line, item.end().column) > (best.end().line, best.end().column) {
                best = item;
            }
        }
        best.clone()
    });
    let mut start = match &furthest {
        Some(f) => pos(f.end().line, if f.is_comment() { parent.start().column } else { f.start().column }),
        None => parent.start(),
    };
    let leading = leading_lines.unwrap_or({
        if use_first_line || prepend_to_document {
            0
        } else if child.is_section() {
            2
        } else {
            1
        }
    });
    start.line += leading;
    let mut shift = span(start.line - child.start().line, start.column - child.start().column);

    // First item of a container that removals emptied: it reuses the rows they vacated, so only its extra lines
    // advance what follows. After several removals their accumulated offset would also shift the child: cancel it.
    let child_span = get_span(child.loc());
    let was_emptied = !stringify && previous.is_none() && !parent.is_inline() && parent.emptied_by_remove.get();
    let single_removal = was_emptied && !parent.had_non_last_removal.get();
    if was_emptied {
        parent.emptied_by_remove.set(false);
        parent.had_non_last_removal.set(false);
        if !single_removal {
            let stale = if parent.is_section() { exit_offset(root, &parent.k()) } else { enter_offset(root, parent) };
            shift.lines += stale.map_or(1, |s| -s.lines);
        }
    }
    let lines = if prepend_to_document {
        child_span.lines + 1
    } else {
        child_span.lines + leading - if was_emptied { 2 } else { 1 }
    };
    Ok((shift, span(lines, child_span.columns)))
}

struct Positioning {
    new_line: bool,
    comma_space: i64,
    comma_handling: bool,
    is_last: bool,
    comma_before: bool,
    comma_after: bool,
    trailing_comma: bool,
    indent_width: i64,
}
impl Default for Positioning {
    fn default() -> Self {
        Self {
            new_line: false,
            comma_space: 2,
            comma_handling: false,
            is_last: false,
            comma_before: false,
            comma_after: false,
            trailing_comma: false,
            indent_width: DEFAULT_INDENT_WIDTH,
        }
    }
}

/// How far to shift an inline child, and the offset for what follows it.
fn calculate_inline_positioning(parent: &Node, child: &Node, index: usize, o: &Positioning) -> (Span, Span) {
    let outer = parent.loc();
    let previous = index.checked_sub(1).and_then(|i| parent.at(i));
    let mut start = match &previous {
        Some(p) if !o.new_line => p.end(),
        Some(p) => pos(p.end().line, if p.is_comment() { outer.start.column } else { p.start().column }),
        None => outer.start,
    };
    if previous.is_none() && o.new_line {
        // Line up with the row that will follow rather than with the opening bracket at the end of `key = [`.
        let following = parent.items_ref().iter().skip(index + 1).find(|i| !i.is_comment()).map(Node::start);
        if let Some(following) = following {
            start.column = following.column;
        } else if outer.end.line > outer.start.line {
            let preserved = if parent.is_inline() { parent.inline_indent_column.get() } else { None };
            start.column = preserved.unwrap_or(outer.end.column - 1 + o.indent_width);
        }
    }
    let mut leading = 0;
    if o.new_line {
        leading = 1;
    } else if o.comma_before && o.comma_handling {
        start.column += o.comma_space;
    } else if o.comma_before || (!o.comma_handling && previous.is_some()) || (o.comma_handling && previous.is_none()) {
        start.column += 1;
    }
    start.line += leading;
    let shift = span(start.line - child.start().line, start.column - child.start().column);

    let child_span = get_span(child.loc());
    let lines = child_span.lines + leading - 1;
    if !o.comma_handling {
        return (shift, span(lines, child_span.columns));
    }
    let mut columns = child_span.columns;
    match &previous {
        // The appended item moves a shared-line closing delimiter onto its row: keep the delimiter's gap.
        Some(p) if o.new_line && o.is_last && outer.end.line == p.end().line => {
            columns -= p.end().column - p.start().column;
        }
        _ => {
            if o.comma_before || o.comma_after {
                columns += o.comma_space;
            }
            // Appended after an item that had the trailing comma: the comma is already counted.
            if o.trailing_comma && !(o.comma_before && !o.comma_after && o.is_last) {
                columns += 1;
            }
        }
    }
    (shift, span(lines, columns))
}

fn comma_space_of(container: &Node) -> i64 {
    container.comma_space.get().unwrap_or(2)
}

fn insert_inline(parent: &Node, child: &Node, index: usize, indent_width: i64) -> Result<(Span, Span)> {
    if !child.is_inline_item() {
        return Err(Error::new(format!("Incompatible child type \"{}\"", child.ty().as_str())));
    }
    let previous = index.checked_sub(1).and_then(|i| parent.at(i));
    let is_last = index == parent.len();
    let next = parent.at(index);
    splice_in(parent, index, child);
    if let Some(previous) = &previous {
        previous.comma.set(true);
    }
    if !is_last {
        child.comma.set(true);
    }

    // One item per line, unless the neighbours share a line (their positions looking settled), or the closing brace
    // shares the last row's line: a new line would land inside or past what occupies it.
    let shares_line = match (&previous, &next) {
        (Some(p), Some(n)) => n.start().line == p.end().line && n.start().column >= p.end().column,
        (Some(p), None) => {
            parent.layout.get() != Some(true) && parent.is_inline_table() && p.end().line == parent.end().line
        }
        _ => false,
    };
    Ok(calculate_inline_positioning(
        parent,
        child,
        index,
        &Positioning {
            new_line: per_line(parent, Some(child)) && !shares_line,
            comma_space: comma_space_of(parent),
            comma_handling: true,
            is_last,
            comma_before: previous.is_some(),
            comma_after: !is_last,
            trailing_comma: is_last && child.comma.get(),
            indent_width,
        },
    ))
}

/// Removes `node` (or the item wrapping it) from `parent`, with a comment on its line.
pub(crate) fn remove(root: &Node, parent: &Node, node: &Node, host: Option<&Node>) -> Result<()> {
    if !parent.has_items() {
        return Err(Error::new(format!("Unsupported parent type \"{}\" for remove", parent.ty().as_str())));
    }
    if !root.stringify_root.get() {
        mark_mutation(root, parent, None);
    }
    let index = parent
        .index_of(node)
        .or_else(|| parent.items_ref().iter().position(|i| i.has_item() && i.it() == *node))
        .ok_or_else(|| Error::new("Node not found in parent for removal"))?;
    let node = parent.items_mut().remove(index);
    let previous = index.checked_sub(1).and_then(|i| parent.at(i));
    let mut next = parent.at(index);
    let loc = node.loc();
    let mut removed_span = get_span(loc);

    if let Some(comment) = next.clone().filter(|n| n.is_comment() && n.start().line == loc.end.line) {
        removed_span = get_span(Location { start: loc.start, end: comment.end() });
        parent.items_mut().remove(index);
        next = parent.at(index);
    }

    let is_inline =
        previous.as_ref().is_some_and(Node::is_inline_item) || next.as_ref().is_some_and(Node::is_inline_item);
    // A pending offset on the previous item will still move this one, whose own position is stale until then.
    let previous_exit = previous.as_ref().and_then(|p| exit_offset(root, p)).unwrap_or(span(0, 0));
    let previous_on_same_line = previous.as_ref().is_some_and(|p| p.end().line == loc.start.line + previous_exit.lines);
    let next_on_same_line = next.as_ref().is_some_and(|n| n.start().line == loc.end.line);
    let keep_line = is_inline && (previous_on_same_line || next_on_same_line);
    let mut offset = span(
        -(removed_span.lines - i64::from(keep_line)),
        // Whole lines went away: what follows needs no column adjustment.
        if keep_line { -removed_span.columns } else { 0 },
    );

    let block = !parent.is_inline();
    if let Some(next) = next.as_ref().filter(|n| block && !keep_line && n.start().line > loc.end.line) {
        // A section owns the blank line above it, which goes away with it. The gap below belongs to what follows.
        let extra = if previous.is_some() {
            let preceding = parent.items_ref().iter().take(index).map(|i| i.end().line).max().unwrap_or(-1);
            if node.is_section() { loc.start.line + previous_exit.lines - preceding - 1 } else { 0 }
        } else if next.is_section() {
            // `next` moves to the top of the container, where its separator would be a stray blank line.
            next.start().line + exit_offset(root, &node).map_or(0, |o| o.lines) - loc.end.line - 1
        } else {
            0
        };
        if extra > 0 {
            offset.lines -= extra;
        }
    }

    // Emptied: a single-line container needs no offsets, and neither does a multi-line one whose item started on the
    // bracket's line (the caller tightens it). A multi-line one keeps the line offset for its closing bracket.
    let outer = parent.loc();
    let multiline_inline = !block && outer.end.line > outer.start.line;
    let from_container_line = multiline_inline && loc.start.line == outer.start.line;
    let emptied = previous.is_none() && next.is_none();
    if emptied
        && multiline_inline
        && !from_container_line
        && loc.start.line > outer.start.line
        && outer.end.line > loc.end.line
    {
        parent.preserved_multiline_empty.set(true);
    }
    if emptied && (!multiline_inline || from_container_line) {
        offset = span(0, 0);
        if block { parent.emptied_by_remove.set(true) } else { parent.needs_tighten.set(true) }
    }
    if !emptied && block {
        parent.had_non_last_removal.set(true);
    }

    let comma_gap = if block { 2 } else { comma_space_of(parent) };
    if is_inline {
        match (&previous, &next) {
            (Some(previous), None) => {
                // The new last item takes over the trailing comma, or the lack of it.
                previous.comma.set(node.comma.get());
                if previous_on_same_line {
                    // The closing bracket moves to right after the remaining item.
                    offset.columns = previous.end().column - loc.end.column - previous_exit.columns;
                }
            }
            (Some(_), Some(_)) if previous_on_same_line => offset.columns -= comma_gap,
            (None, Some(_)) if !per_line(parent, None) => offset.columns -= comma_gap,
            _ => {}
        }
    }

    if let Some(removed) = exit_offset(root, &node) {
        offset.lines += removed.lines;
        // Its columns only matter to content of the same line.
        if keep_line {
            offset.columns += removed.columns;
        }
    }
    // Before the remaining siblings. For a section that is after its key, or the header itself would move.
    if let Some(previous) = &previous {
        add_exit_offset(root, previous, offset);
    } else if parent.is_section() {
        add_exit_offset(root, &parent.k(), offset);
    } else {
        add_enter_offset(root, parent, offset);
    }
    let offset = match &previous {
        Some(previous) => exit_offset(root, previous),
        None if parent.is_section() => exit_offset(root, &parent.k()),
        None => enter_offset(root, parent),
    }
    .unwrap_or(offset);
    root.dirty_root.set(true);

    // Comments inside a multi-line inline container live in the host: the one on the removed line goes, the ones above
    // it are pre-compensated for the offset that will shift them.
    if multiline_inline
        && root != parent
        && let Some(host) = host.or(root.has_items().then_some(root))
    {
        let container = enclosing_inline_value(parent, host).loc();
        let outer = parent.loc();
        let removed_line = node.start().line;
        host.items_mut().retain(|item| {
            let at = item.start();
            if !item.is_comment() || at.line < container.start.line || at.line > container.end.line {
                return true;
            }
            if at.line == removed_line && (at.line < outer.end.line || at.column < outer.end.column) {
                return false;
            }
            if offset.lines != 0 && at.line < removed_line {
                shift_lines(item, -offset.lines);
            }
            true
        });
    }
    Ok(())
}

/// Sets a block container's end to the furthest end among its header and items: the offsets of a removed child can
/// leave it short of what remains.
pub(crate) fn recalc_container_end(container: &Node) {
    let mut end = container.start();
    let ends =
        container.key().map(|k| k.end()).into_iter().chain(container.items().iter().map(Node::end)).collect::<Vec<_>>();
    for e in ends {
        if (e.line, e.column) > (end.line, end.column) {
            end = e;
        }
    }
    container.set_end(end);
}

pub(crate) fn apply_bracket_spacing(root: &Node, node: &Node, bracket_spacing: bool) {
    let Some(last) = node.last_item().filter(|_| bracket_spacing) else { return };
    add_enter_offset(root, node, span(0, 1));
    add_exit_offset(root, &last, span(0, 1));
    root.dirty_root.set(true);
}

pub(crate) fn apply_trailing_comma(root: &Node, node: &Node, trailing_commas: bool) {
    let Some(last) = node.last_item().filter(|_| trailing_commas) else { return };
    last.comma.set(true);
    add_exit_offset(root, &last, span(0, 1));
    root.dirty_root.set(true);
}

/// Folds the pending offsets of `root` into the positions of its whole tree.
pub(crate) fn apply_writes(root: &Node) {
    struct Walk {
        enter: HashMap<u64, Span>,
        exit: HashMap<u64, Span>,
        lines: i64,
        columns: HashMap<i64, i64>,
    }
    impl Walk {
        fn visit(&mut self, node: &Node) {
            if node.is_kv() {
                let line = node.start().line + self.lines;
                let columns = self.columns.get(&line).copied().unwrap_or(0);
                let key = self.exit.get(&node.k().id).map_or(0, |o| o.columns);
                node.equals.set(node.equals.get() + columns + key);
            }
            {
                let mut loc = node.lm();
                loc.start.line += self.lines;
                let column = self.columns.entry(loc.start.line).or_insert(0);
                loc.start.column += *column;
                if let Some(entering) = self.enter.get(&node.id) {
                    self.lines += entering.lines;
                    *column += entering.columns;
                }
            }
            for child in [node.key(), node.value(), node.item()].into_iter().flatten() {
                self.visit(&child);
            }
            for child in node.items_ref().iter() {
                self.visit(child);
            }
            {
                let mut loc = node.lm();
                loc.end.line += self.lines;
                let column = self.columns.entry(loc.end.line).or_insert(0);
                loc.end.column += *column;
                if let Some(exiting) = self.exit.get(&node.id) {
                    self.lines += exiting.lines;
                    *column += exiting.columns;
                }
            }
            if node.is_document() || node.is_section() {
                recalc_container_end(node);
            }
        }
    }
    if !root.dirty_root.replace(false) {
        return;
    }
    let mut walk =
        Walk { enter: root.enter_offsets.take(), exit: root.exit_offsets.take(), lines: 0, columns: HashMap::new() };
    walk.visit(root);
}

pub(crate) fn shift_node(node: &Node, by: Span) -> Result<()> {
    shift_node_with(node, by, false, false)
}

fn generated_container(node: &Node) -> bool {
    node.is_inline() && node.layout.get().is_some()
}
fn unpositioned_container(node: &Node) -> bool {
    generated_container(node) && !node.positioned.get()
}

fn is_leaf(node: &Node) -> bool {
    matches!(
        node.ty(),
        NodeType::Key
            | NodeType::String
            | NodeType::Integer
            | NodeType::Float
            | NodeType::Boolean
            | NodeType::DateTime
            | NodeType::Comment
    )
}

/// Moves a subtree. The end column of a multi-line node only follows its start for generated containers, whose
/// positions are relative to the origin.
pub(crate) fn shift_node_with(node: &Node, by: Span, first_line_only: bool, shift_multiline_end: bool) -> Result<()> {
    if by.lines == 0 && by.columns == 0 {
        return Ok(());
    }
    let start_line = node.start().line;
    let on_first_line = |n: &Node| !first_line_only || n.start().line == start_line;
    let moved = |n: &Node| {
        let first = on_first_line(n);
        let generated_end = || {
            if first_line_only && !shift_multiline_end {
                return false;
            }
            if n.is_inline_item() {
                let inner = n.it();
                return unpositioned_container(&inner) || inner.is_kv() && unpositioned_container(&inner.v());
            }
            unpositioned_container(n) || n.is_kv() && generated_container(&n.v())
        };
        let follows = first && (n.end().line == n.start().line || generated_end());
        let mut loc = n.lm();
        if first {
            loc.start.column += by.columns;
        }
        if follows {
            loc.end.column += by.columns;
        }
        loc.start.line += by.lines;
        loc.end.line += by.lines;
    };

    if node.is_kv() && is_leaf(&node.v()) {
        let first = on_first_line(node);
        let key = node.k();
        let key_first = on_first_line(&key);
        moved(node);
        if first {
            node.equals.set(node.equals.get() + by.columns);
        }
        let mut loc = key.lm();
        if key_first {
            loc.start.column += by.columns;
            loc.end.column += by.columns;
        }
        loc.start.line += by.lines;
        loc.end.line += by.lines;
        drop(loc);
        moved(&node.v());
        return Ok(());
    }

    let mut pending = vec![node.clone()];
    while let Some(current) = pending.pop() {
        if current.is_kv() && on_first_line(&current) {
            current.equals.set(current.equals.get() + by.columns);
        }
        if !current.is_document() {
            moved(&current);
        }
        pending.extend(current.key());
        pending.extend(current.value());
        pending.extend(current.item());
        pending.extend(current.items());
    }
    Ok(())
}

/// Whether insertions put each item on its own row. Judged by start lines alone, so an item that continues on a
/// multi-line item's last line still counts: `insert` handles that shape itself.
pub(crate) fn per_line(container: &Node, excluded: Option<&Node>) -> bool {
    if let Some(multiline) = container.layout.get() {
        return multiline;
    }
    if container.len() == 0 {
        return false;
    }
    if !container.is_multiline() {
        return false;
    }
    let starts: Vec<i64> =
        container.items_ref().iter().filter(|i| Some(*i) != excluded).map(|i| i.start().line).collect();
    starts.windows(2).all(|pair| pair[1] > pair[0])
}
