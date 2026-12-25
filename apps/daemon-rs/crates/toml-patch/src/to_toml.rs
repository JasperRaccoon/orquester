//! Port of `to-toml.ts`: the three emitters. `to_toml` paints nodes at their coordinates, `to_toml_cursor` copies
//! untouched source and writes the rest in structural order, `to_toml_sequential` writes generated trees.
use crate::cst::{Leaf, Node, NodeType, Source};
use crate::cst_source::{get_node_source, original_first_child_started_after_opener, source_structure_unchanged};
use crate::js::{len16, repeat, split_lines};
use crate::location::{Location, Position, pos};
use crate::toml_format::{NewLine, TomlFormat};
use rt_core::{Error, Result};
use std::collections::HashSet;

/// The text of a leaf node.
fn leaf_text(node: &Node) -> Option<std::rc::Rc<str>> {
    match node.ty() {
        NodeType::Boolean => Some(if matches!(node.leaf(), Leaf::Bool(true)) { "true" } else { "false" }.into()),
        NodeType::Key
        | NodeType::String
        | NodeType::Integer
        | NodeType::Float
        | NodeType::DateTime
        | NodeType::Comment => Some(node.raw()),
        _ => None,
    }
}

fn header_text(node: &Node) -> String {
    let raw = node.it().raw();
    if node.ty() == NodeType::TableKey { format!("[{raw}]") } else { format!("[[{raw}]]") }
}

fn trailing_newlines(format: &TomlFormat) -> Result<String> {
    repeat(format.new_line.as_str(), format.trailing_newline)
}

/// `.replace(/\r\n|\n/g, newLine)`.
fn normalize_newlines(text: &str, new_line: NewLine) -> String {
    split_lines(text).join(new_line.as_str())
}

// ---- painting ----

/// Lines as UTF-16, so columns index them.
struct Canvas(Vec<Vec<u16>>);

impl Canvas {
    fn line(&mut self, number: i64) -> Result<&mut Vec<u16>> {
        let missing = || Error::type_error("Cannot read properties of undefined (reading 'substring')");
        let index = usize::try_from(number - 1).map_err(|_| missing())?;
        if self.0.len() <= index {
            self.0.resize(index + 1, Vec::new());
        }
        self.0.get_mut(index).ok_or_else(missing)
    }
    /// Replaces columns `start..end` of a line, padding up to `start` with spaces.
    fn splice(line: &mut Vec<u16>, start: Option<i64>, text: &str, end: Option<i64>) {
        let after: Vec<u16> = end.map_or(Vec::new(), |e| line.get(e.max(0) as usize..).unwrap_or(&[]).to_vec());
        line.resize(start.unwrap_or(0).max(0) as usize, u16::from(b' '));
        line.extend(text.encode_utf16());
        line.extend(after);
    }
    fn write(&mut self, loc: Location, raw: &str) -> Result<()> {
        if loc.start.line == loc.end.line {
            Self::splice(self.line(loc.start.line)?, Some(loc.start.column), raw, Some(loc.end.column));
            return Ok(());
        }
        let raw_lines = split_lines(raw);
        let expected = loc.end.line - loc.start.line + 1;
        if raw_lines.len() as i64 != expected {
            return Err(Error::new(format!(
                "Mismatch between location and raw string, expected {expected} lines for \"{raw}\""
            )));
        }
        for (number, text) in (loc.start.line..).zip(raw_lines) {
            let start = (number == loc.start.line).then_some(loc.start.column);
            let end = (number == loc.end.line).then_some(loc.end.column);
            Self::splice(self.line(number)?, start, text, end);
        }
        Ok(())
    }
    fn write_single(&mut self, line: i64, column: i64, text: &str) -> Result<()> {
        Self::splice(self.line(line)?, Some(column), text, Some(column + 1));
        Ok(())
    }

    fn emit(&mut self, node: &Node) -> Result<()> {
        if let Some(text) = leaf_text(node) {
            return self.write(node.loc(), &text);
        }
        match node.ty() {
            NodeType::TableKey | NodeType::TableArrayKey => return self.write(node.loc(), &header_text(node)),
            NodeType::Table | NodeType::TableArray => self.emit(&node.k())?,
            NodeType::KeyValue => {
                self.write_single(node.start().line, node.equals.get(), "=")?;
                self.emit(&node.k())?;
                return self.emit(&node.v());
            }
            NodeType::InlineArray | NodeType::InlineTable => {
                let (open, close) = if node.is_inline_array() { ("[", "]") } else { ("{", "}") };
                let start = node.start();
                let mut closing = pos(node.end().line, node.end().column - 1);
                if let Some(last) = node.last_item() {
                    let end = last.end();
                    if (end.line, end.column) > (closing.line, closing.column) {
                        closing = pos(end.line, end.column + i64::from(last.comma.get()));
                    }
                }
                self.write_single(start.line, start.column, open)?;
                self.write_single(closing.line, closing.column, close)?;
            }
            NodeType::InlineItem => {
                self.emit(&node.it())?;
                if node.comma.get() {
                    self.write_single(node.end().line, node.end().column, ",")?;
                }
            }
            _ => {}
        }
        for item in node.items_ref().iter() {
            self.emit(item)?;
        }
        Ok(())
    }
}

pub(crate) fn to_toml(nodes: &[Node], format: &TomlFormat) -> Result<String> {
    let mut canvas = Canvas(Vec::new());
    for node in nodes {
        canvas.emit(node)?;
    }
    if format.use_tabs_for_indentation {
        // The lines of a multiline string after its opening are value content, not indentation.
        fn collect(node: &Node, lines: &mut HashSet<i64>) {
            if node.is_string() {
                lines.extend(node.start().line + 1..=node.end().line);
            }
            for item in node.items_ref().iter() {
                collect(item, lines);
            }
            if node.is_kv() {
                collect(&node.v(), lines);
            }
            if node.is_inline_item() {
                collect(&node.it(), lines);
            }
        }
        let mut content = HashSet::new();
        for node in nodes {
            collect(node, &mut content);
        }
        for (number, line) in (1..).zip(canvas.0.iter_mut()) {
            if !content.contains(&number) {
                line.iter_mut().take_while(|u| **u == u16::from(b' ')).for_each(|u| *u = u16::from(b'\t'));
            }
        }
    }
    let lines: Vec<String> = canvas.0.iter().map(|l| String::from_utf16_lossy(l)).collect();
    Ok(lines.join(format.new_line.as_str()) + &trailing_newlines(format)?)
}

// ---- structural order ----

struct Writer<'f> {
    format: &'f TomlFormat,
    out: String,
    line: i64,
    column: i64,
}

impl<'f> Writer<'f> {
    fn new(format: &'f TomlFormat) -> Self {
        Self { format, out: String::new(), line: 1, column: 0 }
    }
    fn append(&mut self, text: &str) {
        self.out.push_str(text);
        match text.rfind('\n') {
            None => self.column += len16(text),
            Some(last) => {
                self.line += text.matches('\n').count() as i64;
                self.column = len16(&text[last + 1..]);
            }
        }
    }
    fn spaces(&mut self, count: i64) {
        self.append(&" ".repeat(count.max(0) as usize));
    }
    fn indent(&mut self, width: i64) {
        let unit = if self.format.use_tabs_for_indentation { "\t" } else { " " };
        self.append(&unit.repeat(width.max(0) as usize));
    }
    fn new_lines(&mut self, count: i64) {
        self.append(&self.format.new_line.as_str().repeat(count.max(0) as usize));
    }
    fn advance_to(&mut self, target: Position) {
        if target.line > self.line {
            self.new_lines(target.line - self.line);
            self.indent(target.column);
        } else if target.line == self.line && target.column > self.column {
            // At the start of a line the gap is indentation and follows the document's tabs or spaces.
            if self.column == 0 { self.indent(target.column) } else { self.spaces(target.column - self.column) }
        } else if !self.out.is_empty() && (target.line, target.column) < (self.line, self.column) {
            self.new_lines(1);
            self.indent(target.column);
        }
    }
    fn relative_gap(&mut self, from: Position, to: Position, absolute_indent: bool) {
        if to.line > from.line {
            self.new_lines(to.line - from.line);
            if absolute_indent { self.spaces(to.column) } else { self.indent(to.column) }
        } else if to.line == from.line && to.column > from.column {
            self.spaces(to.column - from.column);
        }
    }
    fn finish(self) -> Result<String> {
        Ok(normalize_newlines(&self.out, self.format.new_line) + &trailing_newlines(self.format)?)
    }
}

/// Past an inline item and its comma.
fn after_item(item: &Node) -> Position {
    pos(item.end().line, item.end().column + i64::from(item.comma.get()))
}
fn after_opener(container: &Node) -> Position {
    pos(container.start().line, container.start().column + 1)
}
fn before_closer(container: &Node) -> Position {
    pos(container.end().line, container.end().column - 1)
}

/// Same text: sources are compared as strings, not by identity.
fn same_source(a: &Source, b: &Source) -> bool {
    std::rc::Rc::ptr_eq(a, b) || a == b
}
fn same_node_source(a: &Node, b: &Node) -> bool {
    match (&*a.source.borrow(), &*b.source.borrow()) {
        (Some(a), Some(b)) => same_source(a, b),
        (None, None) => true,
        _ => false,
    }
}
fn slice(source: &[u16], start: usize, end: usize) -> &[u16] {
    let end = end.min(source.len());
    source.get(start.min(end)..end).unwrap_or(&[])
}

struct CursorEmitter<'f> {
    w: Writer<'f>,
    copied: Vec<(Source, usize, usize)>,
    hosted_comments: Vec<Node>,
    consumed_comments: HashSet<u64>,
    /// Direct values of block-level key-values: emptied, they keep the row of their closing bracket.
    block_level: HashSet<u64>,
}

/// Source-aware emitter: clean nodes copy their original text, dirty ones are written in structural order, so a stale
/// coordinate can add whitespace but never overwrite later text.
pub(crate) fn to_toml_cursor(roots: &[Node], format: &TomlFormat) -> Result<String> {
    let mut e = CursorEmitter {
        w: Writer::new(format),
        copied: Vec::new(),
        hosted_comments: Vec::new(),
        consumed_comments: HashSet::new(),
        block_level: HashSet::new(),
    };
    for root in roots {
        e.collect_comments(root);
    }
    e.mark_block_level(roots);
    for root in roots {
        e.emit(root, true)?;
    }
    e.w.finish()
}

fn direct_children(node: &Node) -> Vec<Node> {
    let mut out = Vec::new();
    out.extend(node.key());
    out.extend(node.value());
    out.extend(node.item());
    out.extend(node.items());
    out
}

fn source_text_is(node: &Node, text: &str) -> bool {
    match (&*node.source.borrow(), node.range.get()) {
        (Some(source), Some((start, end))) => slice(source, start, end).iter().copied().eq(text.encode_utf16()),
        _ => false,
    }
}

fn source_subtree_reusable(node: &Node) -> bool {
    let mut pending = vec![node.clone()];
    while let Some(current) = pending.pop() {
        if current.dirty.get() {
            return false;
        }
        let ok = match leaf_text(&current) {
            Some(text) => source_text_is(&current, &text),
            None => source_structure_unchanged(&current),
        };
        if !ok {
            return false;
        }
        pending.extend(direct_children(&current));
    }
    true
}

fn can_copy_whole_node(node: &Node) -> bool {
    !matches!(
        node.ty(),
        NodeType::Document | NodeType::InlineItem | NodeType::TableKey | NodeType::TableArrayKey
    ) && (leaf_text(node).is_some() || source_structure_unchanged(node))
}

/// The original text between two items when it is only whitespace.
fn source_gap(container: &Node, previous: Option<&Node>, current: Option<&Node>) -> Option<String> {
    let source = get_node_source(container)?;
    let range = container.range.get()?;
    let no_range = |n: Option<&Node>| n.is_some_and(|n| n.range.get().is_none());
    if container.is_inline_array()
        && container.generated_nested_table_host.get()
        && (current.is_none() || no_range(previous) || no_range(current))
    {
        return None;
    }
    if [previous, current].into_iter().flatten().any(|n| !same_node_source(n, container)) {
        return None;
    }
    let start = previous.and_then(|p| p.range.get()).map_or(range.0 + 1, |r| r.1);
    let end = current.and_then(|c| c.range.get()).map_or(range.1.saturating_sub(1), |r| r.0);
    if end < start {
        return None;
    }
    let mut gap = slice(&source, start, end);
    if previous.is_some_and(|p| p.comma.get()) && gap.first() == Some(&u16::from(b',')) {
        gap = &gap[1..];
    }
    gap.iter().all(|u| matches!(u, 0x09 | 0x20 | 0x0d | 0x0a)).then(|| String::from_utf16_lossy(gap))
}

fn comment_belongs_to(comment: &Node, container: &Node) -> bool {
    match (comment.range.get(), container.range.get()) {
        (Some(c), Some(r)) => {
            container.source.borrow().is_some()
                && same_node_source(comment, container)
                && c.0 >= r.0
                && c.1 <= r.1
        }
        _ => false,
    }
}

impl CursorEmitter<'_> {
    fn collect_comments(&mut self, node: &Node) {
        if node.is_comment() {
            self.hosted_comments.push(node.clone());
        }
        if node.is_kv() {
            self.collect_comments(&node.v());
        } else if node.is_inline_item() {
            self.collect_comments(&node.it());
        } else {
            for item in node.items_ref().iter() {
                self.collect_comments(item);
            }
        }
    }
    fn mark_block_level(&mut self, items: &[Node]) {
        for item in items {
            if item.is_kv() {
                let value = item.v();
                if value.is_inline() {
                    self.block_level.insert(value.id);
                }
            } else if item.is_section() {
                self.mark_block_level(&item.items());
            }
        }
    }
    /// The not yet written comments of `container` that `keep` accepts, in source order.
    fn comments_of(&self, container: &Node, keep: impl Fn(Location) -> bool) -> Vec<Node> {
        let mut found: Vec<Node> = self
            .hosted_comments
            .iter()
            .filter(|c| !self.consumed_comments.contains(&c.id) && comment_belongs_to(c, container) && keep(c.loc()))
            .cloned()
            .collect();
        found.sort_by_key(|c| (c.start().line, c.start().column));
        found
    }
    fn write_comments(&mut self, comments: &[Node], mut from: Position) -> Position {
        for comment in comments {
            self.w.relative_gap(from, comment.start(), false);
            self.w.append(&comment.raw());
            self.consumed_comments.insert(comment.id);
            from = comment.end();
        }
        from
    }

    fn emit_inline_items(&mut self, container: &Node) -> Result<()> {
        let generated_multiline = container.is_inline_table() && container.generated_nested_table.get();
        let outer = container.loc();
        let mut previous: Option<Node> = None;
        for current in container.items() {
            let from = previous.as_ref().map_or_else(|| after_opener(container), after_item);
            let at = current.start();
            let before = self.comments_of(container, |c| {
                c.start.line >= from.line
                    && c.end.line <= at.line
                    && (c.start.line > from.line || c.start.column >= from.column)
                    && (c.end.line < at.line || c.end.column <= at.column)
                    && c.start.line >= outer.start.line
                    && c.end.line <= outer.end.line
            });
            if !before.is_empty() {
                let from = self.write_comments(&before, from);
                self.w.relative_gap(from, at, false);
            } else if let Some(gap) = source_gap(container, previous.as_ref(), Some(&current)) {
                self.w.append(&gap);
            } else if previous.as_ref().is_some_and(|p| at.line == p.end().line)
                && !same_node_source(&current, container)
            {
                self.w.spaces(container.comma_space.get().unwrap_or(2) - 1);
            } else {
                self.w.relative_gap(from, at, generated_multiline);
            }
            self.emit(&current, false)?;

            let end = current.end();
            for comment in self.hosted_comments.clone() {
                let c = comment.loc();
                if self.consumed_comments.contains(&comment.id)
                    || !comment_belongs_to(&comment, container)
                    || c.start.line != end.line
                    || c.start.column < end.column
                    || c.start.line < outer.start.line
                    || c.end.line > outer.end.line
                {
                    continue;
                }
                self.w.spaces(c.start.column - after_item(&current).column);
                self.w.append(&comment.raw());
                self.consumed_comments.insert(comment.id);
            }
            previous = Some(current);
        }

        let from = previous.as_ref().map_or_else(|| after_opener(container), after_item);
        let trailing =
            self.comments_of(container, |c| c.start.line >= from.line && c.end.line <= outer.end.line);
        if !trailing.is_empty() {
            let from = self.write_comments(&trailing, from);
            self.w.relative_gap(from, before_closer(container), false);
        } else if let Some(gap) = source_gap(container, previous.as_ref(), None) {
            self.w.append(&gap);
        } else if let Some(previous) = previous {
            if generated_multiline && previous.comma.get() {
                self.w.spaces(1);
            }
            self.w.relative_gap(from, before_closer(container), generated_multiline);
        } else if let (Some(source), Some((start, end))) = (get_node_source(container), container.range.get()) {
            let original = slice(&source, start, end);
            let last_newline = original.iter().rposition(|u| matches!(u, 0x0a | 0x0d));
            let keep = self.block_level.contains(&container.id) || container.preserved_multiline_empty.get();
            if let Some(at) = last_newline.filter(|_| keep && original_first_child_started_after_opener(container)) {
                let tail = slice(original, at + 1, original.len().saturating_sub(1));
                let blank = tail.iter().take_while(|u| matches!(u, 0x09 | 0x20)).count();
                self.w.new_lines(1);
                self.w.append(&String::from_utf16_lossy(&tail[..blank]));
            }
        }
        Ok(())
    }

    fn emit(&mut self, node: &Node, place: bool) -> Result<()> {
        if self.consumed_comments.contains(&node.id) {
            return Ok(());
        }
        let origin = get_node_source(node).zip(node.range.get());
        if let Some((source, (start, end))) = &origin {
            if self.copied.iter().any(|(s, from, to)| from <= start && to >= end && same_source(s, source)) {
                return Ok(());
            }
            if can_copy_whole_node(node) && source_subtree_reusable(node) {
                if place {
                    self.w.advance_to(node.start());
                }
                self.w.append(&String::from_utf16_lossy(slice(source, *start, *end)));
                self.copied.push((source.clone(), *start, *end));
                return Ok(());
            }
        }

        match node.ty() {
            NodeType::Document => {
                for item in node.items() {
                    self.emit(&item, true)?;
                }
            }
            NodeType::Table | NodeType::TableArray => {
                self.emit(&node.k(), place)?;
                for item in node.items() {
                    self.emit(&item, true)?;
                }
            }
            NodeType::TableKey | NodeType::TableArrayKey => {
                if place {
                    self.w.advance_to(node.start());
                }
                self.w.append(&header_text(node));
            }
            NodeType::KeyValue => {
                let line = node.start().line;
                if place {
                    self.w.advance_to(node.start());
                }
                let (key, value, equals) = (node.k(), node.v(), node.equals.get());
                self.emit(&key, false)?;
                self.w.relative_gap(key.end(), pos(line, equals), false);
                self.w.append("=");
                self.w.relative_gap(pos(line, equals + 1), value.start(), false);
                self.emit(&value, false)?;
            }
            NodeType::InlineArray | NodeType::InlineTable => {
                let (open, close) = if node.is_inline_array() { ("[", "]") } else { ("{", "}") };
                if place {
                    self.w.advance_to(node.start());
                }
                self.w.append(open);
                self.emit_inline_items(node)?;
                self.w.append(close);
            }
            NodeType::InlineItem => {
                let inner = node.it();
                self.emit(&inner, false)?;
                if node.comma.get() {
                    if let (Some((source, (_, end))), Some((_, inner_end))) = (&origin, inner.range.get()) {
                        if same_node_source(&inner, node) {
                            let before = slice(source, inner_end, *end);
                            if before.iter().all(|u| matches!(u, 0x09 | 0x20)) {
                                self.w.append(&String::from_utf16_lossy(before));
                            }
                        }
                    }
                    self.w.append(",");
                }
            }
            _ => {
                if place {
                    self.w.advance_to(node.start());
                }
                self.w.append(&leaf_text(node).unwrap_or_default());
            }
        }
        Ok(())
    }
}

/// Emitter for generated trees, whose positions are already consistent: the same bytes `to_toml` paints.
pub(crate) fn to_toml_sequential(roots: &[Node], format: &TomlFormat) -> Result<String> {
    fn emit(w: &mut Writer<'_>, node: &Node, place: bool) {
        if !node.is_document() && !node.is_section() && !node.is_inline_item() && place {
            w.advance_to(node.start());
        }
        match node.ty() {
            NodeType::Document => node.items_ref().iter().for_each(|item| emit(w, item, true)),
            NodeType::Table | NodeType::TableArray => {
                emit(w, &node.k(), place);
                node.items_ref().iter().for_each(|item| emit(w, item, true));
            }
            NodeType::TableKey | NodeType::TableArrayKey => w.append(&header_text(node)),
            NodeType::KeyValue => {
                let (line, key, value, equals) = (node.start().line, node.k(), node.v(), node.equals.get());
                emit(w, &key, false);
                w.relative_gap(key.end(), pos(line, equals), false);
                w.append("=");
                w.relative_gap(pos(line, equals + 1), value.start(), false);
                emit(w, &value, false);
            }
            NodeType::InlineArray | NodeType::InlineTable => {
                let (open, close) = if node.is_inline_array() { ("[", "]") } else { ("{", "}") };
                let generated = node.is_inline_table() && node.generated_nested_table.get();
                w.append(open);
                let mut from = after_opener(node);
                for item in node.items_ref().iter() {
                    w.relative_gap(from, item.start(), generated);
                    emit(w, item, false);
                    from = after_item(item);
                }
                if let Some(last) = node.last_item() {
                    w.relative_gap(from, before_closer(node), generated);
                    if generated && last.comma.get() {
                        w.spaces(1);
                    }
                }
                w.append(close);
            }
            NodeType::InlineItem => {
                emit(w, &node.it(), false);
                if node.comma.get() {
                    w.append(",");
                }
            }
            _ => w.append(&leaf_text(node).unwrap_or_default()),
        }
    }
    let mut w = Writer::new(format);
    for root in roots {
        emit(&mut w, root, true);
    }
    w.finish()
}
