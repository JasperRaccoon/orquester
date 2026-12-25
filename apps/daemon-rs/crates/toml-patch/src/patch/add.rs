//! Port of `patch.ts`, the `Add` branch of `applyChanges`.
use super::apply::{Patcher, first_section_index, is_prefix_matched, row_key};
use super::preserve::{dotted_key_separators, preserve_dotted_key_spacing};
use super::structural::{convert_nested_inline_tables, convert_to_section, regenerate_value};
use super::{parent_of, value_at};
use crate::comment_alignment::{inline_insert_column_delta, preserve_aligned_inline_comment_for_delta};
use crate::comment_ownership::find_host_container;
use crate::cst::Node;
use crate::find_by_path::{Path, PathPart, find_by_path, key_to_path};
use crate::formatter::{array_had_trailing_commas, calculate_table_depth, table_had_trailing_commas};
use crate::generate::{generate_inline_item, generate_key_value, generate_table_array, key_to_raw};
use crate::inline_layout::prepare_inserted_nested_inline_container;
use crate::js::len16;
use crate::location::span;
use crate::parse_js::parse_js;
use crate::to_js::{ParseOptions, items_to_js};
use crate::value::ToTomlTable;
use crate::writer::{
    InsertOptions, apply_bracket_spacing, apply_writes, enter_offset, insert, insert_with, per_line, shift_node_with,
};
use rt_core::Result;

/// A row with an inline table before its first member: `{ a = 1 }`.
fn is_spaced(table: &Node) -> bool {
    table.at(0).is_some_and(|first| first.start().column - table.start().column > 1)
}

/// The key-value a dotted key takes its spacing from.
fn find_dotted_key_style(node: &Node, prefix: &[String]) -> Option<Node> {
    if node.is_kv() {
        let key = node.path();
        if key.len() > prefix.len() && key.starts_with(prefix) && !dotted_key_separators(&node.k().raw()).is_empty() {
            return Some(node.clone());
        }
    }
    node.value()
        .into_iter()
        .chain(node.item())
        .chain(node.items())
        .find_map(|child| find_dotted_key_style(&child, prefix))
}

/// Where a dotted key goes in an inline table: before its sibling named `before`.
fn inline_table_add_index(parent: &Node, child: &Node, before: Option<&str>) -> Option<usize> {
    let mut wanted = child.path().to_vec();
    if wanted.len() < 2 {
        return None;
    }
    *wanted.last_mut()? = before?.to_owned();
    parent.items_ref().iter().position(|item| item.is_inline_item() && row_key(item).is_some_and(|key| *key == wanted))
}

/// The nested sections of a separately generated entry get its full key: `[k]` inside `[[a.b]]` is `[a.b.k]`.
fn prefix_nested_section_keys(node: &Node, prefix: &[String], upper_case: bool) {
    for section in node.items().iter().filter(|item| item.is_section()) {
        let (header, key) = (section.k(), section.k().it());
        let full = [prefix, &key.parts()[..]].concat();
        let raw = key_to_raw(&full, upper_case);
        key.set_parts(full);
        key.set_raw(&raw);
        let start = header.start().column + 1;
        let mut loc = key.lm();
        loc.start.column = start;
        loc.end.column = start + len16(&raw);
        header.lm().end.column = loc.end.column + 1;
        drop(loc);
        prefix_nested_section_keys(section, prefix, upper_case);
    }
}

impl Patcher<'_> {
    fn trailing_comma_for_added_item(&self, container: &Node, detected: bool) -> bool {
        self.removed_trailing_commas.get(&container.id).copied().unwrap_or(detected)
    }

    fn aot_entry_uses_dotted_key(&self, entry: &Node, relative: &[String]) -> bool {
        let full = [&entry.path()[..], relative].concat();
        let below = |key: &[String], prefix: &[String]| key.len() > prefix.len() && key.starts_with(prefix);
        entry.items_ref().iter().any(|item| item.is_kv() && below(&item.path(), relative))
            || self.doc.items_ref().iter().any(|item| item.is_section() && below(&item.path(), &full))
    }

    /// Writes the inline tables of a new entry as dotted keys where the entry before it does.
    fn preserve_aot_entry_dotted_keys(&self, entry: Node, style_entry: &Node) -> Result<Node> {
        let mut rows = Vec::new();
        let mut changed = false;
        for item in entry.items() {
            let mut replacement = Vec::new();
            if item.is_kv() && item.v().is_inline_table() && self.aot_entry_uses_dotted_key(style_entry, &item.path()) {
                for nested in item.v().items().iter().filter(|n| n.is_inline_item() && n.it().is_kv()) {
                    let nested = nested.it();
                    let object = items_to_js(std::slice::from_ref(&nested), &[], ParseOptions::default())?;
                    let value = match value_at(&object, &key_to_path(&nested.path())) {
                        Some(value) => regenerate_value(value, self.format)?,
                        None => None,
                    };
                    if let Some(value) = value {
                        let key = [&item.path()[..], &nested.path()[..]].concat();
                        replacement.push(generate_key_value(&key, value, false, true)?);
                    }
                }
            }
            if replacement.is_empty() {
                rows.push(item);
            } else {
                rows.append(&mut replacement);
                changed = true;
            }
        }
        if !changed {
            return Ok(entry);
        }
        let rebuilt = generate_table_array(&entry.path(), self.upper());
        for row in &rows {
            insert(&rebuilt, &rebuilt, row)?;
        }
        apply_writes(&rebuilt);
        Ok(rebuilt)
    }

    /// Where a new `[[entry]]` goes among the document's items.
    fn aot_entry_position(&self, child: Node, parent_path: &[PathPart], index: Option<usize>) -> Result<(Node, usize)> {
        let doc = &self.doc;
        let entry = |index: usize| {
            let mut path: Path = parent_path.to_vec();
            path.push(PathPart::Index(index));
            self.find(&path)
        };
        if let Some(at) = index.and_then(entry).and_then(|after| doc.index_of(&after)) {
            return Ok((child, at));
        }
        let Some(before) = index.and_then(|i| i.checked_sub(1)).and_then(entry) else {
            return Ok((child, doc.len()));
        };
        let at = doc.index_of(&before).map_or(0, |i| i + 1);
        if !before.is_table_array() {
            return Ok((child, at));
        }
        // After the last sub-table of the entry before it, wherever that is: a header in between would take it over.
        let key = before.path();
        let last = doc.items_ref().iter().skip(at).rposition(|item| {
            let sub = item.path();
            item.is_section() && sub.len() > key.len() && sub.starts_with(&key)
        });
        let child = if child.is_table_array() { self.preserve_aot_entry_dotted_keys(child, &before)? } else { child };
        Ok((child, last.map_or(at, |i| at + i + 1)))
    }

    /// The container a new key or element goes into: the nearest one on its path.
    fn insertion_parent(&self, path: &[PathPart]) -> Node {
        let parent = (0..path.len())
            .rev()
            .find_map(|len| self.find(&path[..len]).filter(|c| !is_prefix_matched(c, &path[..len])))
            .unwrap_or_else(|| self.doc.clone());
        if parent.is_kv() {
            parent.v()
        } else if parent.is_inline_item() && parent.it().is_kv() {
            parent.it().v()
        } else if parent.is_inline_item() && parent.it().is_inline() {
            parent.it()
        } else {
            parent
        }
    }

    /// Restores the key segments an earlier change removed. A second such insert into one container meets stale
    /// positions.
    fn restored(&mut self, parent: &Node, child: &Node, path: &[PathPart]) -> Result<Option<Node>> {
        let restored = self.restore_missing_key_segments(parent_of(path), child, path)?;
        if restored.is_some() && self.restored_containers.contains(&parent.id) {
            self.flush();
        }
        Ok(restored)
    }

    /// A new table takes its inner trailing comma from its siblings, not from the one after the element.
    fn match_sibling_trailing_comma(&self, parent: &Node, item: Node, path: &[PathPart]) -> Result<Node> {
        let table = item.it();
        if !table.is_inline_table() || table.len() == 0 {
            return Ok(item);
        }
        let sibling = parent.items().iter().map(Node::it).find(|other| *other != table && other.is_inline_table());
        let Some(wanted) = sibling.map(|s| table_had_trailing_commas(&s)) else { return Ok(item) };
        if wanted == table_had_trailing_commas(&table) {
            return Ok(item);
        }
        // Built anew, as an existing layout would keep the column of the comma.
        let value = match self.updated_value(path)? {
            Some(value) => self.inline_value(&value, |f| f.trailing_comma = wanted)?,
            None => None,
        };
        let Some(value) = value else { return Ok(item) };
        let rebuilt = generate_inline_item(value);
        rebuilt.comma.set(item.comma.get());
        Ok(rebuilt)
    }

    pub fn add(&mut self, path: &[PathPart], before: Option<&str>) -> Result<()> {
        let doc = self.doc.clone();
        let mut child = find_by_path(&self.updated, path)?;
        let parent_path = parent_of(path);
        // An object key has no index: it goes last.
        let mut index = path.last().and_then(PathPart::as_index);
        let first_level_index = index.is_some() && parent_path.last().and_then(PathPart::as_index).is_none();

        let mut is_aot = child.is_table_array();
        if first_level_index && !is_aot {
            let mut first = parent_path.to_vec();
            first.push(PathPart::Index(0));
            is_aot = self.find(&first).is_some_and(|sibling| sibling.is_table_array());
        }
        // The document's own shape wins: an element of `key = [...]` stays inline.
        if is_aot && first_level_index {
            let array = self.find(parent_path).map(|p| if p.is_kv() { p.v() } else { p });
            if let Some(array) = array.filter(Node::is_inline_array) {
                let value = match self.updated_value(path)? {
                    Some(value) => self.inline_value(&value, |_| {})?,
                    None => None,
                };
                if let Some(table) = value {
                    child = generate_inline_item(table.clone());
                    is_aot = false;
                    let siblings = array.items();
                    let mut siblings = siblings.iter().map(Node::it).filter(|s| s.is_inline_table() && s.len() > 0);
                    if table.is_inline_table()
                        && table.len() > 0
                        && !is_spaced(&table)
                        && siblings.next().is_some_and(|s| is_spaced(&s))
                    {
                        apply_bracket_spacing(&doc, &table, true);
                    }
                }
            }
        }
        // The converse: the new value was written inline, the array is `[[key]]`.
        if is_aot
            && !child.is_table_array()
            && let Some(value) = self.updated_value(path)?
        {
            let key: Vec<String> = parent_path.iter().filter_map(|p| p.as_key().map(str::to_owned)).collect();
            let fresh = generate_table_array(&key, self.upper());
            let table = value.to_toml_table()?;
            for item in parse_js(&table, self.format)?.items() {
                insert(&fresh, &fresh, &item)?;
            }
            prefix_nested_section_keys(&fresh, &key, self.upper());
            apply_writes(&fresh);
            child = fresh;
        }

        let parent = if child.is_table() {
            doc.clone()
        } else if is_aot {
            let (placed, at) = self.aot_entry_position(child, parent_path, index)?;
            child = placed;
            index = Some(at);
            doc.clone()
        } else {
            self.insertion_parent(path)
        };

        if parent.is_inline() {
            child = self.regenerate_inline_child(&parent, path, &child)?;
            prepare_inserted_nested_inline_container(&parent, &child, self.format.indent_width)?;
        }
        if parent.is_inline_array() {
            let row = self.find(parent_path).filter(Node::is_kv);
            if let (Some(row), Some(container)) = (row, self.find(parent_of(parent_path))) {
                let delta = inline_insert_column_delta(&parent, &child, index);
                if delta != 0 {
                    preserve_aligned_inline_comment_for_delta(&container, &row, delta);
                }
            }
        }
        // A new item is measured against the one before it, whose own position is pending after a first insertion.
        let multiline = parent.is_inline() && parent.is_multiline();
        if multiline && self.inserted_containers.contains(&parent.id) {
            self.flush();
        }
        let host = if parent.is_inline() { find_host_container(&doc, &parent) } else { None };

        if parent.is_table_array() || parent.is_inline_array() || parent.is_document() {
            self.add_to_list(&parent, child, path, index, host.as_ref())?;
        } else if parent.is_inline_table() {
            self.add_to_inline_table(&parent, &child, path, before, host.as_ref())?;
        } else {
            self.add_to_table(&parent, child, path)?;
        }
        if multiline {
            self.inserted_containers.insert(parent.id);
        }
        Ok(())
    }

    fn add_to_list(
        &mut self,
        parent: &Node,
        mut child: Node,
        path: &[PathPart],
        mut index: Option<usize>,
        host: Option<&Node>,
    ) -> Result<()> {
        let doc = self.doc.clone();
        if parent.is_inline_array() && child.is_inline_item() {
            let comma = self.trailing_comma_for_added_item(parent, array_had_trailing_commas(parent));
            let table = child.it();
            let first_multiline_table = parent.len() == 0 && table.is_inline_table() && per_line(&table, None);
            child.comma.set(first_multiline_table || comma);
            child = self.match_sibling_trailing_comma(parent, child, path)?;
        }
        if self.format.inline_table_start > 0 && parent.is_document() && child.is_table() {
            let separate = convert_nested_inline_tables(&child, &doc, self.format)?;
            insert_with(&doc, parent, &child, InsertOptions { index, ..Default::default() })?;
            for table in separate {
                insert(&doc, &doc, &table)?;
            }
            return Ok(());
        }

        let block = !parent.is_inline_array();
        if block && child.is_inline_item() {
            child = child.it();
        }
        // A root key must not end up inside the last section.
        if parent.is_document() && child.is_kv() {
            index = first_section_index(&doc).or(index);
        }
        let mut restored = None;
        if block && child.is_kv() {
            restored = self.restored(parent, &child, path)?;
        }
        let child = restored.clone().unwrap_or(child);
        // An offset pending on the container itself, left by a removal, would also move what is inserted first.
        if (parent.is_inline_array() && parent.len() == 0) || (index == Some(0) && enter_offset(&doc, parent).is_some())
        {
            self.flush();
        }
        if child.is_kv() {
            let path = child.path();
            let style = path
                .split_last()
                .filter(|(_, prefix)| !prefix.is_empty())
                .and_then(|(_, prefix)| find_dotted_key_style(&doc, prefix));
            if let Some(style) = style {
                let key = child.k();
                preserve_dotted_key_spacing(&key, &style.k().raw());
                let equals = key.end().column + style.equals.get() - style.k().end().column;
                let delta = equals - child.equals.replace(equals);
                shift_node_with(&child.v(), span(0, delta), true, false)?;
                if !child.is_multiline() {
                    child.lm().end.column += delta;
                }
            }
        }
        insert_with(&doc, parent, &child, InsertOptions { index, host, ..Default::default() })?;
        if restored.is_some() {
            self.restored_containers.insert(parent.id);
        }
        Ok(())
    }

    fn add_to_inline_table(
        &mut self,
        parent: &Node,
        child: &Node,
        path: &[PathPart],
        before: Option<&str>,
        host: Option<&Node>,
    ) -> Result<()> {
        let doc = self.doc.clone();
        if parent.len() == 0 {
            // Emptied earlier in this patch: its offset is pending, and it is one line now.
            self.flush();
            if parent.needs_tighten.get() && parent.is_multiline() {
                let line = parent.start().line;
                parent.lm().end.line = line;
            }
        }
        let comma = self.trailing_comma_for_added_item(parent, table_had_trailing_commas(parent));
        let mut restored = None;
        let row = if child.is_kv() {
            child.clone()
        } else if child.is_inline_item() && child.it().is_kv() {
            restored = self.restored(parent, &child.it(), path)?;
            restored.clone().unwrap_or_else(|| child.it())
        } else {
            return insert_with(&doc, parent, child, InsertOptions { host, ..Default::default() });
        };
        let index = inline_table_add_index(parent, &row, before);
        let item = generate_inline_item(row);
        item.comma.set(comma);
        insert_with(&doc, parent, &item, InsertOptions { index, host, ..Default::default() })?;
        if restored.is_some() {
            self.restored_containers.insert(parent.id);
        }
        Ok(())
    }

    fn add_to_table(&mut self, parent: &Node, mut child: Node, path: &[PathPart]) -> Result<()> {
        let doc = self.doc.clone();
        if self.format.inline_table_start > 0 && child.is_kv() && child.v().is_inline_table() && parent.is_table() {
            let key = [&parent.path()[..], &child.path()[..]].concat();
            if calculate_table_depth(&key) < i64::from(self.format.inline_table_start) {
                return convert_to_section(&child, parent, &doc, self.format);
            }
            return insert(&doc, parent, &child);
        }
        if child.is_inline_item() && parent.is_table() {
            child = child.it();
        }
        let mut restored = None;
        if parent.is_table() && child.is_kv() {
            restored = self.restored(parent, &child, path)?;
        }
        let child = restored.clone().unwrap_or(child);
        // A gap to the comments that are all the table has.
        let only_comments = parent.is_table() && parent.len() > 0 && parent.items_ref().iter().all(Node::is_comment);
        let leading_lines = only_comments.then_some(2);
        insert_with(&doc, parent, &child, InsertOptions { leading_lines, ..Default::default() })?;
        if restored.is_some() {
            self.restored_containers.insert(parent.id);
        }
        Ok(())
    }
}
