//! Port of `patch.ts`, `applyChanges`: the state shared by the change handlers and the clean-up passes after them.
use super::preserve::{extend_key, json_key_raw, set_raw_and_end};
use super::structural::regenerate_value;
use super::{Explicit, derive, key_has_prefix, single, value_at, walk};
use crate::comment_ownership::remove_member;
use crate::cst::{Node, NodeSet};
use crate::diff::{Change, Move};
use crate::find_by_path::{Path, PathPart, find_parent, key_to_path, try_find_by_path};
use crate::formatter::{array_had_trailing_commas, normalize_inline_container_rows, table_had_trailing_commas};
use crate::generate::{generate_inline_item, generate_key_value};
use crate::inline_format::{
    find_inline_container_depth, find_inline_container_parent, has_structural_multiline_rows,
    resolve_inline_container_layout,
};
use crate::inline_layout::position_generated_nested_inline_tables;
use crate::js::len16;
use crate::location::span;
use crate::parse_js::{parse_js, parse_js_at};
use crate::to_js::{ParseOptions, items_to_js};
use crate::toml_format::{MultilineContainerMode, TomlFormat};
use crate::update_order::apply_key_order_moves;
use crate::value::{TomlTable, TomlValue};
use crate::writer::{
    apply_bracket_spacing, apply_writes, insert_at, mark_dirty, per_line, remove, replace, shift_node,
};
use indexmap::IndexMap;
use rt_core::Result;
use std::collections::HashMap;
use std::rc::Rc;

pub(super) struct Patcher<'a> {
    pub doc: Node,
    pub updated: Node,
    pub format: &'a TomlFormat,
    /// Nodes that may own the comments above them.
    pub eligible: NodeSet,
    /// The value as the caller gave it.
    pub raw: &'a TomlTable,
    pub explicit: Explicit,
    /// Arrays of tables that lost every entry but are still wanted, by dotted name: they come back as `[]`.
    pub emptied: IndexMap<String, Path>,
    /// Tables written in place of something else, whose gap to the comment above is closed at the end.
    pub materialised: NodeSet,
    pub restored_containers: NodeSet,
    /// Multi-line inline containers inserted into: only a second insertion meets stale positions.
    pub inserted_containers: NodeSet,
    pub removed_trailing_commas: HashMap<u64, bool>,
    pub object_moves: Vec<Move>,
    pub replaced_arrays: Vec<Node>,
    /// Inline containers put in as a replacement, with the node whose row they sit on.
    pub replaced_containers: Vec<(Node, Node)>,
    path_cache: HashMap<u64, Path>,
}

/// The key of a row or section.
pub(super) fn row_key(node: &Node) -> Option<Rc<Vec<String>>> {
    let row = if node.is_inline_item() { node.it() } else { node.clone() };
    (row.is_kv() || node.is_section()).then(|| row.path())
}

/// The container directly holding `target` (or the item wrapping it).
pub(super) fn find_structural_parent(node: &Node, target: &Node) -> Option<Node> {
    if node.is_kv() {
        return find_structural_parent(&node.v(), target);
    }
    if node.is_inline_item() {
        return find_structural_parent(&node.it(), target);
    }
    let items = node.items_ref();
    if items.iter().any(|item| item == target || (item.is_inline_item() && item.it() == *target)) {
        return Some(node.clone());
    }
    items.iter().find_map(|item| find_structural_parent(item, target))
}

/// The document items whose key starts with `prefix`: what makes up a key that has no node of its own.
pub(super) fn items_by_prefix(document: &Node, prefix: &[PathPart]) -> Vec<Node> {
    document.items().into_iter().filter(|item| !item.is_comment() && key_has_prefix(&item.path(), prefix)).collect()
}
pub(super) fn items_by_key(document: &Node, prefix: &[String]) -> Vec<Node> {
    items_by_prefix(document, &key_to_path(prefix))
}

/// The first `[table]` or `[[array]]`: a root key-value has to stay above it, or it would belong to that section.
pub(super) fn first_section_index(document: &Node) -> Option<usize> {
    document.items_ref().iter().position(Node::is_section)
}

/// Moves a root key-value back above the first section.
pub(super) fn hoist_root_key_value(document: &Node, key_value: &Node) -> Result<()> {
    let (Some(at), Some(section)) = (document.index_of(key_value), first_section_index(document)) else {
        return Ok(());
    };
    if section > at {
        return Ok(());
    }
    remove(document, document, key_value, None)?;
    // An insert measures against its neighbours, whose offsets are pending until now.
    apply_writes(document);
    insert_at(document, document, key_value, section)
}

/// An empty inline container after its only item was removed: `[]`, `{}`.
fn tighten_inline_container_end(node: &Node) {
    let last = node.last_item();
    let mut loc = node.lm();
    match last {
        Some(last) => loc.end.column = last.end().column + 1,
        None => {
            loc.end.line = loc.start.line;
            loc.end.column = loc.start.column + 2;
        }
    }
}

/// Where the item's content really ends once a container inside it was tightened.
fn resolve_inner_end_column(item: &Node) -> i64 {
    if item.is_inline_item() {
        let inner = item.it();
        let value = if inner.is_kv() { inner.v() } else { inner };
        if value.is_inline() {
            return value.end().column;
        }
    }
    item.end().column
}

/// Pulls up what follows a tightened container inside the inline containers around it.
fn compact_ancestors(root: &Node, target: &Node) -> Result<()> {
    fn locate(node: &Node, target: &Node, path: &mut Vec<Node>) -> bool {
        path.push(node.clone());
        let found = node == target
            || [node.value(), node.item()].into_iter().flatten().any(|child| locate(&child, target, path))
            || node.items().iter().any(|child| locate(child, target, path));
        if !found {
            path.pop();
        }
        found
    }
    let mut path = Vec::new();
    if !locate(root, target, &mut path) {
        return Ok(());
    }
    let Some(row) = path.iter().rfind(|n| n.is_inline_item()) else { return Ok(()) };
    let lines = target.end().line - row.end().line;
    if lines == 0 {
        return Ok(());
    }
    let Some(index) = path.iter().take(path.len() - 1).rposition(Node::is_inline) else { return Ok(()) };
    let (container, child) = (&path[index], &path[index + 1]);
    let Some(child_index) = container.index_of(child) else { return Ok(()) };
    let Some(next) = container.at(child_index + 1) else { return Ok(()) };

    let gap = next.start().column - child.end().column;
    let columns = resolve_inner_end_column(child) + gap - next.start().column;
    for item in container.items().iter().skip(child_index + 1) {
        shift_node(item, span(lines, columns))?;
    }
    container.lm().end.column += columns;
    for node in path.iter().filter(|n| *n != target && n.end().line > target.end().line) {
        node.lm().end.line += lines;
    }
    for node in path.iter().rev() {
        if node.is_kv() {
            let value = node.v();
            node.set_end(value.end());
            if value != *target && value.is_inline_table() {
                node.lm().end.column += columns;
            }
        } else if node.is_inline_item() {
            node.set_end(node.it().end());
        }
    }
    Ok(())
}

/// Recalculates the ends of the single-line containers around tightened ones, innermost first.
fn recalc_inline_container_ends(node: &Node) {
    for child in [node.value(), node.item()].into_iter().flatten().chain(node.items()) {
        recalc_inline_container_ends(&child);
    }
    if let Some(last) = node.last_item().filter(|_| node.is_inline() && !node.is_multiline()) {
        node.lm().end.column += resolve_inner_end_column(&last) - last.end().column;
    }
}

/// The comments of an array live beside its key: they go when the array is emptied.
fn cleanup_orphaned_comments(document: &Node) -> Result<()> {
    fn visit(node: &Node, document: &Node) -> Result<()> {
        if node.is_kv() {
            let value = node.v();
            if value.is_inline_array() && value.len() == 0 {
                let first: Path = node.path().iter().take(1).cloned().map(PathPart::Key).collect();
                let lines = node.start().line..=node.end().line;
                find_parent(document, &first)?
                    .items_mut()
                    .retain(|item| !item.is_comment() || !lines.contains(&item.start().line));
            }
            return visit(&value, document);
        }
        if node.is_inline_item() {
            return visit(&node.it(), document);
        }
        // By index, as the document's own items shrink under the walk.
        let mut index = 0;
        while let Some(item) = node.at(index) {
            visit(&item, document)?;
            index += 1;
        }
        Ok(())
    }
    visit(document, document)
}

/// Makes the subtree be written from its positions: its ranges point into a snippet of its own.
fn delete_subtree_ranges(node: &Node) {
    node.range.set(None);
    for child in node.items() {
        delete_subtree_ranges(&child);
    }
    if !node.is_section() {
        for child in [node.item(), node.key(), node.value()].into_iter().flatten() {
            delete_subtree_ranges(&child);
        }
    }
}

impl<'a> Patcher<'a> {
    pub fn new(
        doc: Node,
        updated: Node,
        format: &'a TomlFormat,
        eligible: NodeSet,
        raw: &'a TomlTable,
        explicit: Explicit,
    ) -> Self {
        Self {
            doc,
            updated,
            format,
            eligible,
            raw,
            explicit,
            emptied: IndexMap::new(),
            materialised: NodeSet::new(),
            restored_containers: NodeSet::new(),
            inserted_containers: NodeSet::new(),
            removed_trailing_commas: HashMap::new(),
            object_moves: Vec::new(),
            replaced_arrays: Vec::new(),
            replaced_containers: Vec::new(),
            path_cache: HashMap::new(),
        }
    }

    pub fn run(mut self, changes: &[Change]) -> Result<()> {
        for change in changes {
            match change {
                Change::Add { path, before } => self.add(path, before.as_deref())?,
                Change::Edit { path } => self.edit(path)?,
                Change::Remove { path, .. } => self.remove(path)?,
                Change::Move(m) => self.relocate(m)?,
                Change::Rename { path, from, to } => self.rename(path, from, to)?,
            }
        }
        self.finish()
    }

    pub fn flush(&self) {
        apply_writes(&self.doc);
    }
    pub fn upper(&self) -> bool {
        self.format.escape_sequence_upper_case
    }
    pub fn find(&self, path: &[PathPart]) -> Option<Node> {
        try_find_by_path(&self.doc, path)
    }

    /// The updated value at `path`, as the updated document spells it.
    pub fn updated_value(&self, path: &[PathPart]) -> Result<Option<TomlValue>> {
        let updated = items_to_js(&self.updated.items(), &[], ParseOptions::default())?;
        Ok(value_at(&updated, path).cloned())
    }

    /// Whether the caller wants an empty table at `path`.
    pub fn wants_empty_table(&self, path: &[PathPart]) -> bool {
        value_at(self.raw, path).and_then(TomlValue::as_table).is_some_and(|t| t.is_empty())
    }

    /// A new value node for what the caller has at `path`, with clean positions.
    pub fn fresh_value(&self, path: &[PathPart]) -> Result<Option<Node>> {
        match value_at(self.raw, path) {
            Some(value) => regenerate_value(value, self.format),
            None => Ok(None),
        }
    }

    pub fn track_adjacent_comment(&mut self, table: &Node) {
        let previous = self.doc.index_of(table).and_then(|i| i.checked_sub(1)).and_then(|i| self.doc.at(i));
        if previous.is_some_and(|p| p.is_comment() && p.end().line + 1 == table.start().line) {
            self.materialised.insert(table.id);
        }
    }

    /// The full data path of a node in the document.
    pub fn absolute_path_of(&mut self, target: &Node) -> Option<Path> {
        fn walk(node: &Node, target: &Node, path: &Path, indexes: &mut HashMap<Vec<String>, usize>) -> Option<Path> {
            if node == target {
                return Some(path.clone());
            }
            if node.is_kv() {
                return walk(&node.v(), target, path, indexes);
            }
            if node.is_inline_item() {
                return walk(&node.it(), target, path, indexes);
            }
            node.items().iter().enumerate().find_map(|(i, item)| {
                let mut full = path.clone();
                match row_key(item) {
                    Some(key) => {
                        full.extend(key_to_path(&key));
                        if item.is_table_array() {
                            let next = indexes.entry(key.to_vec()).or_insert(0);
                            full.push(PathPart::Index(*next));
                            *next += 1;
                        }
                    }
                    None if item.is_inline_item() => full.push(PathPart::Index(i)),
                    None => {}
                }
                walk(item, target, &full, indexes)
            })
        }
        if let Some(cached) = self.path_cache.get(&target.id) {
            return Some(cached.clone());
        }
        let found = walk(&self.doc, target, &Vec::new(), &mut HashMap::new())?;
        self.path_cache.insert(target.id, found.clone());
        Some(found)
    }

    /// Replaces a section by a key-value whose parent only exists through dotted keys: a header for it would clash with
    /// them, so the key takes the parent's segments and moves above the sections.
    pub fn extend_key_and_replace(
        &self,
        fresh: &Node,
        parent_key: &[String],
        existing: &Node,
        parent: &Node,
    ) -> Result<()> {
        let key = [parent_key, &fresh.path()].concat();
        let raw = json_key_raw(&key);
        extend_key(fresh, key, &raw)?;
        replace(&self.doc, parent, existing, fresh)?;
        hoist_root_key_value(&self.doc, fresh)
    }

    /// When the parents in `parent_path` no longer exist (an earlier change removed them), gives `child` the missing
    /// segments, answering the node to insert instead.
    pub fn restore_missing_key_segments(
        &self,
        parent_path: &[PathPart],
        child: &Node,
        change_path: &[PathPart],
    ) -> Result<Option<Node>> {
        let real = |path: &[PathPart]| self.find(path).is_some_and(|node| !is_prefix_matched(&node, path));
        if real(parent_path) {
            return Ok(None);
        }
        let known = (1..=parent_path.len()).rev().find(|len| real(&parent_path[..*len])).unwrap_or(0);
        let missing: Option<Vec<String>> = parent_path[known..].iter().map(|p| p.as_key().map(str::to_owned)).collect();
        let Some(mut key) = missing.filter(|m| !m.is_empty()) else { return Ok(None) };
        key.extend(child.path().iter().cloned());
        // Regenerated, as the positions of the updated document mean nothing here.
        if let Some(value) = self.fresh_value(change_path)? {
            return generate_key_value(&key, value, false, self.upper()).map(Some);
        }
        let raw = json_key_raw(&key);
        extend_key(child, key, &raw)?;
        Ok(Some(child.clone()))
    }

    /// Whether `existing` was matched through only the first segments of its dotted key, which the edit collapses:
    /// shortens the key and drops the other rows and sections below the same prefix. `row` is the item holding the
    /// key-value.
    pub fn truncate_key(
        &mut self,
        key_value: &Node,
        row: &Node,
        path: &[PathPart],
        container: Option<&Node>,
    ) -> Result<bool> {
        let key = key_value.path();
        if key.len() < 2 {
            return Ok(false);
        }
        // Only the path's tail past the container's own key takes part.
        let outer = self.absolute_path_of(key_value).map_or(0, |absolute| absolute.len().saturating_sub(key.len()));
        let relative = path.get(outer..).unwrap_or(&[]);
        let matched = (1..=relative.len().min(key.len()))
            .rev()
            .find(|n| key_has_prefix(&key[..*n], &relative[relative.len() - n..]))
            .unwrap_or(0);
        if matched == 0 || matched == key.len() {
            return Ok(false);
        }
        let inline = row.is_inline_item();
        let key: Vec<String> = key[..matched].to_vec();
        let raw = crate::generate::key_to_raw(&key, !inline || self.upper());
        let node = key_value.k();
        node.set_parts(key.clone());
        let old_end = node.end().column;
        set_raw_and_end(&node, &raw);
        let delta = node.start().column + len16(&raw) - old_end;
        key_value.equals.set(key_value.equals.get() + delta);
        let value = key_value.v();
        value.lm().start.column += delta;
        for part in [&value, key_value] {
            if !part.is_multiline() {
                part.lm().end.column += delta;
            }
        }
        // What follows on the row moves too; on a multi-line value's last line nothing did.
        if inline && !key_value.is_multiline() {
            crate::writer::add_exit_offset(&self.doc, key_value, span(0, delta));
        }

        let mut container = container.cloned();
        if inline {
            container = container.map(|c| if c.is_inline_item() { c.it() } else { c });
            container = container.map(|c| if c.is_kv() { c.v() } else { c });
        }
        if let Some(container) = container.filter(|c| c.is_document() || c.is_section() || (inline && c.is_inline())) {
            self.remove_rows(&container, row, |sibling| sibling.starts_with(&key))?;
        }
        Ok(true)
    }

    /// Removes the rows and sections of `container`, last first, whose key passes; never `keep`.
    pub fn remove_rows(&self, container: &Node, keep: &Node, matches: impl Fn(&[String]) -> bool) -> Result<()> {
        for sibling in container.items().iter().rev().filter(|s| *s != keep) {
            if row_key(sibling).is_some_and(|key| matches(&key)) {
                remove_member(&self.doc, container, sibling)?;
            }
        }
        Ok(())
    }

    fn parent_is_multiline(parent: &Node) -> bool {
        per_line(parent, None) || (parent.len() == 0 && parent.is_multiline())
    }

    /// The caller's inline container at `path`, generated in the layout of the place it goes to.
    fn contextual_value(
        &self,
        value: &TomlValue,
        depth: i64,
        parent_is_multiline: bool,
        format: &TomlFormat,
    ) -> Result<Option<Node>> {
        let document = parse_js_at(&single("tmp", value.clone()), format, depth, parent_is_multiline)?;
        Ok(document.at(0).filter(Node::is_kv).map(|wrapper| wrapper.v()))
    }

    pub fn regenerate_inline_child(&self, parent: &Node, path: &[PathPart], child: &Node) -> Result<Node> {
        let same = || Ok(child.clone());
        if !parent.is_inline() || !child.is_inline_item() || (parent.is_inline_table() && !child.it().is_kv()) {
            return same();
        }
        let Some(js_value) = value_at(self.raw, path) else { return same() };
        let is_array = js_value.as_array().is_some();
        if !is_array && !js_value.is_table() {
            return same();
        }
        let format = self.format;
        let depth = find_inline_container_depth(&self.doc, parent).unwrap_or(0) + 1;
        let parent_is_multiline = Self::parent_is_multiline(parent);
        let into_empty_array = parent.is_inline_array() && parent.len() == 0;
        let indent_width = if !self.explicit.indent_width && into_empty_array {
            format.indent_width.max(4)
        } else {
            format.indent_width
        };
        if into_empty_array && !format.use_tabs_for_indentation {
            parent.inline_indent_column.set(Some(indent_width.max(4)));
        }
        let sibling = parent
            .items()
            .iter()
            .map(|item| if parent.is_inline_table() && item.it().is_kv() { item.it().v() } else { item.it() })
            .find(|item| if is_array { item.is_inline_array() } else { item.is_inline_table() });
        let sibling_comma =
            sibling.as_ref().is_some_and(|s| array_had_trailing_commas(s) || table_had_trailing_commas(s));
        let sibling_spacing =
            sibling.as_ref().and_then(|s| s.at(0).map(|first| first.start().column - s.start().column > 1));
        let multiline = resolve_inline_container_layout(is_array, depth, parent_is_multiline, format);
        let contextual = derive(format, |f| {
            f.inline_table_start = 0;
            let mode = MultilineContainerMode::Always(multiline);
            *(if is_array { &mut f.multiline_array } else { &mut f.multiline_table }) = mode;
            if !self.explicit.trailing_comma {
                f.trailing_comma = sibling_comma;
            }
            f.bracket_spacing = sibling_spacing.unwrap_or(f.bracket_spacing);
            f.indent_width = indent_width;
        });
        let Some(value) = self.contextual_value(js_value, depth, parent_is_multiline, &contextual)? else {
            return same();
        };
        if multiline && value.is_inline() {
            let one_line = !value.is_multiline();
            let relaid =
                resolve_inline_container_layout(value.is_inline_array(), depth, parent_is_multiline, &contextual);
            let mut loc = value.lm();
            let start_column = std::mem::replace(&mut loc.start.column, 0);
            if one_line {
                loc.end.column -= start_column;
            } else if relaid {
                loc.end.column = 1;
            }
        }
        if parent.is_inline_table() {
            let row = generate_inline_item(generate_key_value(&child.it().path(), value, false, self.upper())?);
            row.comma.set(child.comma.get());
            return Ok(row);
        }
        let item = generate_inline_item(value.clone());
        if into_empty_array && value.is_inline_table() {
            item.comma.set(true);
        }
        Ok(item)
    }

    pub fn regenerate_inline_replacement(
        &self,
        existing: &Node,
        replacement: &Node,
        path: &[PathPart],
    ) -> Result<Node> {
        let same = || Ok(replacement.clone());
        let unwrap = |node: &Node| if node.is_inline_item() { node.it() } else { node.clone() };
        if !unwrap(replacement).is_inline() {
            return same();
        }
        let Some(js_value) = value_at(self.raw, path) else { return same() };
        let is_array = js_value.as_array().is_some();
        if !is_array && !js_value.is_table() {
            return same();
        }
        let format = self.format;
        let parent = find_inline_container_parent(&self.doc, existing);
        let depth = parent.as_ref().map_or(0, |p| find_inline_container_depth(&self.doc, p).unwrap_or(0) + 1);
        let parent_is_multiline = parent.as_ref().is_some_and(Self::parent_is_multiline);
        let mode = if is_array { format.multiline_array } else { format.multiline_table };
        let old = unwrap(existing);
        // An array spread over lines that becomes a table, or the reverse, stays spread.
        let keeps_source_layout = mode == MultilineContainerMode::Auto
            && old.is_inline()
            && old.is_inline_array() != is_array
            && has_structural_multiline_rows(&old);
        if !keeps_source_layout && !resolve_inline_container_layout(is_array, depth, parent_is_multiline, format) {
            return same();
        }
        let contextual = derive(format, |f| {
            f.inline_table_start = 0;
            *(if is_array { &mut f.multiline_array } else { &mut f.multiline_table }) =
                MultilineContainerMode::Always(true);
            f.trailing_comma &= self.explicit.trailing_comma;
        });
        let Some(value) = self.contextual_value(js_value, depth, parent_is_multiline, &contextual)? else {
            return same();
        };
        if value.is_inline() {
            let column = old.start().column;
            let one_line = !value.is_multiline();
            let mut loc = value.lm();
            loc.end.column = if one_line { loc.end.column + column - loc.start.column } else { 1 };
            loc.start.column = column;
        }
        if replacement.is_inline_item() {
            let item = generate_inline_item(value);
            item.comma.set(replacement.comma.get());
            return Ok(item);
        }
        Ok(value)
    }

    /// The value as an inline node, whatever its depth; `None` when there is none.
    pub fn inline_value(&self, value: &TomlValue, change: impl FnOnce(&mut TomlFormat)) -> Result<Option<Node>> {
        let format = derive(self.format, |f| {
            f.inline_table_start = 0;
            change(f);
        });
        let document = parse_js(&single("tmp", value.clone()), &format)?;
        Ok(document.at(0).filter(Node::is_kv).map(|wrapper| wrapper.v()))
    }

    fn finish(self) -> Result<()> {
        let doc = &self.doc;
        self.flush();

        // Blank lines that appeared between a comment and a table written in place of its old member.
        for pair in doc.items().windows(2) {
            let (previous, table) = (&pair[0], &pair[1]);
            let gap = table.start().line - previous.end().line - 1;
            if previous.is_comment() && table.is_table() && self.materialised.contains(&table.id) && gap > 0 {
                shift_node(table, span(-gap, 0))?;
            }
        }
        // Emptied sections: a single blank line up to the next one.
        let items = doc.items();
        for (i, pair) in items.windows(2).enumerate() {
            let gap = pair[1].start().line - pair[0].end().line - 1;
            if pair[0].is_section() && pair[0].len() == 0 && pair[1].is_section() && gap > 1 {
                for item in &items[i + 1..] {
                    shift_node(item, span(1 - gap, 0))?;
                }
            }
        }

        // Inline containers that lost their only item.
        let mut emptied: Vec<Node> = Vec::new();
        walk(doc, &mut |node| {
            if node.needs_tighten.get() {
                emptied.push(node.clone());
            }
        });
        if !emptied.is_empty() {
            // Measured against settled positions.
            self.flush();
            for node in &emptied {
                tighten_inline_container_end(node);
                node.needs_tighten.set(false);
                apply_bracket_spacing(doc, node, self.format.bracket_spacing);
            }
            self.flush();
            for table in emptied.iter().filter(|n| n.is_inline_table()) {
                compact_ancestors(doc, table)?;
            }
            recalc_inline_container_ends(doc);
        }
        cleanup_orphaned_comments(doc)?;
        self.replace_emptied_table_arrays()?;

        // Last of the changes, as it only rearranges what is there.
        apply_key_order_moves(doc, &self.object_moves, &self.eligible)?;
        if !self.object_moves.is_empty() {
            mark_dirty(doc);
        }
        if !self.replaced_arrays.is_empty() {
            self.flush();
            for array in &self.replaced_arrays {
                position_generated_nested_inline_tables(array, self.format.indent_width)?;
            }
        }
        // Their rows are anchored to the column of the key, which everything above may move.
        if !self.replaced_containers.is_empty() {
            self.flush();
            for (owner, container) in &self.replaced_containers {
                delete_subtree_ranges(container);
                normalize_inline_container_rows(
                    container,
                    owner.start().column,
                    self.format.indent_width,
                    self.format.bracket_spacing,
                )?;
            }
        }
        Ok(())
    }
}

/// A dotted key found through a path that is only its beginning (`a` finding `a.b = 1`) is not a location: its value
/// belongs below that path.
pub(super) fn is_prefix_matched(candidate: &Node, probe: &[PathPart]) -> bool {
    let row = if candidate.is_inline_item() { candidate.it() } else { candidate.clone() };
    if !row.is_kv() {
        return false;
    }
    let key = row.path();
    key.len() > probe.len() || !key_has_prefix(&key, &probe[probe.len() - key.len()..])
}
