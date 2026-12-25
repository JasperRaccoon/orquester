//! Port of `patch.ts`, the `Remove` branch of `applyChanges`.
use super::apply::{Patcher, find_structural_parent, first_section_index, items_by_key, items_by_prefix, row_key};
use super::preserve::{json_key_raw, preserve_escaped_key_raw, set_raw_and_end};
use super::{key_has_prefix, parent_of};
use crate::comment_ownership::{find_host_container, remove_member};
use crate::cst::{Node, NodeType};
use crate::find_by_path::{Path, PathPart, find_by_path, find_parent, join_path, key_to_path, try_find_by_path};
use crate::generate::{generate_inline_item, generate_table};
use crate::location::span;
use crate::parse_toml::parse_all;
use crate::writer::{
    InsertOptions, add_exit_offset, exit_offset, insert_at, insert_with, mark_dirty, remove, set_exit, shift_node,
};
use rt_core::Result;

/// The first node below `node`, in document order, that passes.
fn search(node: &Node, matches: &dyn Fn(&Node) -> bool) -> Option<Node> {
    if matches(node) {
        return Some(node.clone());
    }
    node.value().into_iter().chain(node.item()).chain(node.items()).find_map(|child| search(&child, matches))
}

/// Drops the entry indices of arrays of tables, which document keys do not have.
fn strip_aot_entry_indices(document: &Node, path: &[PathPart]) -> Path {
    let mut stripped = Path::new();
    for part in path {
        let entry = part.as_index().is_some() && items_by_prefix(document, &stripped).iter().any(Node::is_table_array);
        if !entry {
            stripped.push(part.clone());
        }
    }
    stripped
}

/// What is left of `path` below a container at `container`, skipping the entry indices in between.
fn below_container(path: &[PathPart], container: &[PathPart], fallback: usize) -> Vec<String> {
    let skip_indices = |from: usize| from + path.iter().skip(from).take_while(|part| part.as_index().is_some()).count();
    let mut offset = 0;
    let mut matched = 0;
    for part in container {
        let at = skip_indices(offset);
        if path.get(at) != Some(part) {
            break;
        }
        matched += 1;
        offset = at + 1;
    }
    let from = if matched == container.len() { skip_indices(offset) } else { fallback };
    path.iter().skip(from).filter_map(|part| part.as_key().map(str::to_owned)).collect()
}

/// Turns an emptied section into the header of its parent, in place.
fn rename_emptied_section(section: &Node, key: Vec<String>, upper_case: bool) {
    let (header, name) = (section.k(), section.k().it());
    let raw = preserve_escaped_key_raw(&name.raw(), &key, upper_case);
    name.set_parts(key);
    set_raw_and_end(&name, &raw);
    let end = header.start().column + crate::js::len16(&raw) + 2;
    header.lm().end.column = end;
    section.set_end(header.end());
}

impl Patcher<'_> {
    /// `[key]`, for a table left without members.
    fn insert_empty_section(&mut self, key: &[String], index: usize) -> Result<()> {
        let table = generate_table(key, self.upper());
        self.materialised.insert(table.id);
        // An insert measures against its neighbours, whose offsets are pending until now.
        self.flush();
        insert_at(&self.doc, &self.doc, &table, index.min(self.doc.len()))
    }

    pub fn remove(&mut self, path: &[PathPart]) -> Result<()> {
        let doc = self.doc.clone();
        if let Some(node) = self.find(path) {
            return self.remove_node(path, &node);
        }
        // Either every entry of an array of tables, or a key that is only the beginning of longer ones.
        if let Some(first) = self.next_aot_entry(path) {
            return self.remove_table_array(path, &first);
        }
        let key = strip_aot_entry_indices(&doc, path);
        let nodes = items_by_prefix(&doc, &key);
        let Some(first) = nodes.first() else {
            // The error names the path.
            return find_by_path(&doc, path).map(|_| ());
        };
        let index = doc.index_of(first).unwrap_or(doc.len());
        for node in &nodes {
            remove_member(&doc, &doc, node)?;
        }
        let parent = parent_of(&key);
        if key.len() > 1 && items_by_prefix(&doc, parent).is_empty() && self.wants_empty_table(parent_of(path)) {
            let parent: Vec<String> = parent.iter().map(ToString::to_string).collect();
            self.insert_empty_section(&parent, index)?;
        }
        Ok(())
    }

    fn next_aot_entry(&self, path: &[PathPart]) -> Option<Node> {
        let mut first = path.to_vec();
        first.push(PathPart::Index(0));
        self.find(&first).or_else(|| items_by_prefix(&self.doc, path).into_iter().find(Node::is_table_array))
    }

    fn remove_table_array(&mut self, path: &[PathPart], first: &Node) -> Result<()> {
        let doc = self.doc.clone();
        let parent = parent_of(path);
        let parent_key: Vec<String> = parent.iter().map(ToString::to_string).collect();
        let first_index = doc.index_of(first).unwrap_or(usize::MAX);
        let mut in_place = false;
        let only_child = !parent.is_empty()
            && items_by_prefix(&doc, parent)
                .iter()
                .all(|s| s.is_table_array() && s.path().len() == path.len() && key_has_prefix(&s.path(), path));
        if only_child && self.wants_empty_table(parent) {
            // The first entry becomes the parent's header, which keeps the comments above it.
            while let Some(last) = first.last_item() {
                remove_member(&doc, first, &last)?;
            }
            self.flush();
            first.set_ty(NodeType::Table);
            first.k().set_ty(NodeType::TableKey);
            rename_emptied_section(first, parent_key.clone(), self.upper());
            self.track_adjacent_comment(first);
            in_place = true;
        }
        while let Some(entry) = self.next_aot_entry(path) {
            remove_member(&doc, &doc, &entry)?;
        }
        for table in items_by_prefix(&doc, path).iter().filter(|n| n.is_table()) {
            remove_member(&doc, &doc, table)?;
        }
        // Emptied, unless the caller dropped the key altogether.
        if try_find_by_path(&self.updated, path).is_some() {
            self.emptied.insert(join_path(path), path.to_vec());
        }
        if !in_place && !parent.is_empty() && items_by_prefix(&doc, parent).is_empty() && self.wants_empty_table(parent)
        {
            self.insert_empty_section(&parent_key, first_index)?;
        }
        Ok(())
    }

    /// The container that holds `node`, which the parent path may miss: it can match a dotted key, and nested sections
    /// are siblings in the document.
    fn holder_of(&self, node: &Node, path: &[PathPart]) -> Result<Node> {
        let doc = &self.doc;
        let mut parent = find_parent(doc, path)?;
        if parent == *node {
            parent = find_parent(doc, parent_of(path))?;
        }
        if parent == *node {
            parent = find_host_container(doc, node).unwrap_or(parent);
        }
        if parent.is_kv() {
            parent = parent.v();
        }
        if parent.is_inline_item() && parent.it().is_kv() {
            parent = parent.it().v();
        }
        if parent.is_inline_item() && parent.it().is_inline() {
            parent = parent.it();
        }
        if parent.has_items() && parent.index_of(node).is_some() {
            return Ok(parent);
        }
        let host = || if parent.has_items() { None } else { find_host_container(doc, node) };
        Ok(find_structural_parent(doc, node).or_else(host).unwrap_or_else(|| doc.clone()))
    }

    fn remove_node(&mut self, path: &[PathPart], node: &Node) -> Result<()> {
        let doc = self.doc.clone();
        let parent = self.holder_of(node, path)?;
        let parent_path = parent_of(path);

        // The last section of a parent without a header of its own becomes that header, which keeps the comments
        // above it.
        let mut in_place = false;
        if path.len() > 1 && node.is_table() {
            let key = node.path();
            let parent_key = key.split_last().map(|(_, parent)| parent.to_vec()).unwrap_or_default();
            if items_by_key(&doc, &parent_key).iter().all(|s| s == node) && self.wants_empty_table(parent_path) {
                while let Some(last) = node.last_item() {
                    remove(&doc, node, &last, None)?;
                }
                self.flush();
                rename_emptied_section(node, parent_key, self.upper());
                self.track_adjacent_comment(node);
                in_place = true;
            }
        }

        let index = parent.index_of(node);
        let in_inline = node.is_inline_item() && parent.is_inline();
        if in_inline {
            parent.inline_indent_column.set(Some(node.start().column));
            if index.map(|i| i + 1) == Some(parent.len()) {
                self.removed_trailing_commas.insert(parent.id, node.comma.get());
            }
        }
        // Measured now, as the removal may settle the positions of the container.
        let gap = |parent: &Node| parent.end().column - node.end().column;
        let bracket_gap = (in_inline && node.end().line == parent.end().line).then(|| gap(&parent));
        let row = if node.is_inline_item() && node.it().is_kv() { node.it() } else { node.clone() };
        let absolute = self.absolute_path_of(&row);

        if let Some(key) = row_key(node) {
            // The path may match only the first segments of a dotted key: everything below them goes. And what extends
            // the key itself would define it again.
            let mut prefixes: Vec<&[PathPart]> = Vec::new();
            let relative = absolute.as_ref().filter(|_| row.is_kv()).and_then(|a| path.get(a.len() - key.len()..));
            prefixes.extend(relative.filter(|r| !r.is_empty() && r.len() < key.len()));
            let whole = key_to_path(&key);
            prefixes.push(&whole);
            for prefix in prefixes {
                for sibling in parent.items().iter().filter(|s| *s != node) {
                    if row_key(sibling).is_some_and(|k| k.len() > prefix.len() && key_has_prefix(&k, prefix)) {
                        remove_member(&doc, &parent, sibling)?;
                    }
                }
            }
        }
        if !in_place {
            remove_member(&doc, &parent, node)?;
        }
        if in_inline && node.end().line == parent.end().line && index == Some(parent.len()) {
            self.fix_closing_bracket(&parent, bracket_gap.unwrap_or_else(|| gap(&parent)))?;
        }

        if !in_place && path.len() > 1 && node.is_section() {
            let key = node.path();
            let parent_key = key.split_last().map_or(&[][..], |(_, parent)| parent);
            if items_by_key(&doc, parent_key).is_empty() && self.wants_empty_table(parent_path) {
                let index = index.filter(|_| parent.is_document()).unwrap_or(usize::MAX);
                self.insert_empty_section(parent_key, index)?;
            }
        }
        if path.len() > 1 && row.is_kv() && row.path().len() > 1 {
            self.keep_emptied_parent(node, &parent, index, parent_path, absolute.as_deref(), row.path().len())?;
        }

        if node.is_table_array() {
            let mut first = parent_path.to_vec();
            first.push(PathPart::Index(0));
            if self.find(&first).is_none() && try_find_by_path(&self.updated, parent_path).is_some() {
                let key = key_to_path(&node.path());
                self.emptied.insert(join_path(&key), key);
            }
        }
        Ok(())
    }

    /// After the last item of an inline container went, with an offset still pending on the new last one: the bracket
    /// follows that item.
    fn fix_closing_bracket(&self, parent: &Node, gap: i64) -> Result<()> {
        let doc = &self.doc;
        let Some(last) = parent.last_item() else { return Ok(()) };
        // What spans lines keeps its own columns.
        let on_bracket_row = if parent.is_multiline() {
            last.end().line == parent.end().line
        } else {
            parent.items_ref().iter().all(|item| item.end().line == parent.start().line)
        };
        if !on_bracket_row {
            return Ok(());
        }
        self.flush();
        let end = last.end().column + gap;
        parent.lm().end.column = end;
        let owner = search(doc, &|n| n.is_kv() && n.v() == *parent).filter(|o| o.end().line == parent.end().line);
        let Some(owner) = owner else { return Ok(()) };
        owner.lm().end.column = end;
        if let Some(wrapper) = search(doc, &|n| n.is_inline_item() && n.it() == owner) {
            let delta = end - wrapper.end().column;
            wrapper.lm().end.column = end;
            if delta != 0 {
                add_exit_offset(doc, &wrapper, span(0, delta));
                mark_dirty(doc);
                self.flush();
            }
        }
        Ok(())
    }

    /// After removing a dotted key: when its parent has nothing left but is still wanted, writes it as `[parent]`, or
    /// `parent = {}` inside an inline table.
    fn keep_emptied_parent(
        &mut self,
        node: &Node,
        parent: &Node,
        index: Option<usize>,
        parent_path: &[PathPart],
        absolute: Option<&[PathPart]>,
        key_len: usize,
    ) -> Result<()> {
        let doc = self.doc.clone();
        let container = if parent.is_section() || parent.is_inline_table() || parent.is_document() {
            parent.clone()
        } else {
            doc.clone()
        };
        let relative = if container.is_section() {
            let key = key_to_path(&container.path());
            below_container(parent_path, &key, key.len() + usize::from(container.is_table_array()))
        } else if let (true, Some(absolute)) = (container.is_inline_table(), absolute) {
            let key = absolute.get(..absolute.len() - key_len).unwrap_or(&[]);
            below_container(parent_path, key, key.len())
        } else {
            below_container(parent_path, &[], 0)
        };
        let rows_left = container
            .items_ref()
            .iter()
            .any(|item| !item.is_section() && row_key(item).is_some_and(|key| key.starts_with(&relative)));
        let full =
            [if container.is_section() { container.path().to_vec() } else { Vec::new() }, relative.clone()].concat();
        // The container's own header or braces already stand for it when nothing is left of the path.
        if rows_left
            || (relative.is_empty() && !container.is_document())
            || (container.is_table_array() && !items_by_key(&doc, &full).is_empty())
            || !self.wants_empty_table(parent_path)
        {
            return Ok(());
        }

        if !container.is_inline_table() {
            // Below the parent's rows, or after all root keys: a header takes over every row that follows it.
            let at = if container.is_document() {
                first_section_index(&doc)
            } else {
                doc.index_of(&container).map(|i| i + 1)
            };
            return self.insert_empty_section(&full, at.unwrap_or(usize::MAX));
        }
        let text = format!("{} = {{}}", json_key_raw(&relative));
        let rows = parse_all(&text.encode_utf16().collect::<Vec<u16>>())?;
        let Some(row) = rows.into_iter().next().filter(Node::is_kv) else { return Ok(()) };
        let item = generate_inline_item(row);
        item.comma.set(node.is_inline_item() && node.comma.get());
        // The removal may have left an offset on the table itself, and the table is one line now.
        self.flush();
        if container.needs_tighten.get() && container.is_multiline() {
            let line = container.start().line;
            container.lm().end.line = line;
        }
        insert_with(&doc, &container, &item, InsertOptions { index, ..Default::default() })?;
        if self.format.bracket_spacing {
            shift_node(&item, span(0, 1))?;
        }
        // Rows after it start right after its comma, wherever it ended up.
        let next = container.at(index.map_or(0, |i| i + 1)).filter(|next| next.start().line == item.end().line);
        if let (Some(next), Some(mut offset)) = (next, exit_offset(&doc, &item)) {
            offset.columns = item.end().column + 2 - next.start().column;
            set_exit(&doc, &item, offset);
        }
        Ok(())
    }
}
