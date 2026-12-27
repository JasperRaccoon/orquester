//! Port of `patch.ts`, the `Edit` branch of `applyChanges`.
use super::apply::{Patcher, find_structural_parent, hoist_root_key_value, is_prefix_matched, items_by_key};
use super::preserve::{json_key_raw, preserve_formatting, set_raw_and_end};
use super::structural::sink_table;
use super::{derive, parent_of, single, value_at};
use crate::comment_alignment::{preserve_aligned_inline_comment_column, record_inline_table_comment_delta};
use crate::comment_ownership::remove_member;
use crate::cst::Node;
use crate::find_by_path::{PathPart, find_by_path, find_parent};
use crate::formatter::normalize_generated_inline_container_rows;
use crate::generate::{generate_inline_item, generate_table};
use crate::js::len16;
use crate::location::get_span;
use crate::parse_js::parse_js;
use crate::value::TomlValue;
use crate::writer::{insert, insert_at, replace};
use rt_core::Result;

/// Extends the header of a new section, which only has its last segment, with those of its parent.
fn extend_section_key(section: &Node, parent_key: &[String]) {
    let header = section.k();
    let key = header.it();
    let dotted = [parent_key, &key.parts()[..]].concat();
    let raw = json_key_raw(&dotted);
    let delta = len16(&raw) - len16(&key.raw());
    key.set_parts(dotted);
    set_raw_and_end(&key, &raw);
    if !header.is_multiline() {
        header.lm().end.column += delta;
    }
}

impl Patcher<'_> {
    /// The row around `path` whose value is an inline table, with the container of that row.
    fn enclosing_inline_table_row(&self, path: &[PathPart]) -> Option<(Node, Node)> {
        (1..path.len()).rev().find_map(|len| {
            let row = self.find(&path[..len]).filter(|n| n.is_kv() && n.v().is_inline_table())?;
            Some((self.find(&path[..len - 1]).filter(Node::has_items)?, row))
        })
    }

    pub fn edit(&mut self, path: &[PathPart]) -> Result<()> {
        let doc = self.doc.clone();
        let found = find_by_path(&self.updated, path).ok();
        let (Some(mut existing), Some(mut replacement)) = (self.find(path), found) else {
            return self.structural_edit(path);
        };
        // A section whose key also has rows or sections below it: they have to go with the old value.
        if existing.is_kv()
            && replacement.is_table()
            && items_by_key(&doc, &replacement.path()).iter().any(|n| *n != existing)
        {
            return self.structural_edit(path);
        }

        // An element of an inline array stays inline, even though the new array would be written as sections.
        if existing.is_inline_item() && replacement.is_section() {
            let parent = self.find(parent_of(path)).map(|p| if p.is_kv() { p.v() } else { p });
            if let (true, Some(value)) = (parent.is_some_and(|p| p.is_inline_array()), value_at(self.raw, path))
                && let Some(value) = self.inline_value(value, |_| {})?
            {
                replacement = generate_inline_item(value);
            }
        }

        // The parent path may only be the beginning of a dotted key: the rows below the edited key are then in the
        // container of that row.
        let mut container = self.find(parent_of(path));
        if let Some(row) = container.clone().filter(|c| c.is_kv() && is_prefix_matched(c, parent_of(path))) {
            container = find_structural_parent(&doc, &row);
        }
        let row_context = self.enclosing_inline_table_row(path);

        let old_row = if existing.is_inline_item() { existing.it() } else { existing.clone() };
        let new_row = if replacement.is_inline_item() { replacement.it() } else { replacement.clone() };
        let parent;
        if old_row.is_kv() && new_row.is_kv() {
            let truncated = self.truncate_key(&old_row, &existing, path, container.as_ref())?;
            if let Some(container) = container.as_ref().filter(|c| c.is_document() || c.is_section())
                && existing.is_kv()
                && !truncated
            {
                // A key that is no table (any more) cannot have rows or sections below it.
                let key = old_row.path();
                self.remove_rows(container, &existing, |row| row.len() > key.len() && row.starts_with(&key))?;
            }
            let keeps_format = existing.is_inline_item() || replacement.is_kv();
            let (old, mut new) = (old_row.v(), new_row.v());
            if keeps_format {
                preserve_formatting(&old, &new, self.format)?;
            }
            if let Some(container) = container.as_ref().filter(|_| existing.is_kv() && replacement.is_kv()) {
                preserve_aligned_inline_comment_column(container, &existing, &old, &new);
            }
            if truncated {
                // The positions of the updated document no longer fit the shorter key.
                if let Some(fresh) = self.fresh_value(path)? {
                    if keeps_format {
                        preserve_formatting(&old, &fresh, self.format)?;
                    }
                    new = fresh;
                }
            }
            parent = old_row;
            existing = old;
            replacement = new;
        } else {
            if existing.is_section() {
                let done = if existing.is_table() {
                    self.replace_table(&existing, path)?
                } else {
                    self.replace_table_array(&existing, path)?
                };
                if done {
                    return Ok(());
                }
            }
            let found = find_parent(&doc, path)?;
            parent = if existing.is_section() {
                found
            } else if found.is_kv() {
                let array = find_by_path(&doc, parent_of(path))?;
                if array.is_kv() && array.v().is_inline_array() { array.v() } else { found }
            } else if found.is_inline_item() && found.it().is_kv() {
                found.it().v()
            } else if found.is_inline_item() && found.it().is_inline() {
                found.it()
            } else {
                found
            };
        }

        if existing.is_inline_item() && replacement.is_inline_item() {
            if existing.it().is_string() && replacement.it().is_string() {
                preserve_formatting(&existing.it(), &replacement.it(), self.format)?;
                replacement.set_loc(replacement.it().loc());
            }
            replacement.comma.set(existing.comma.get());
        }
        if let Some((container, row)) = row_context {
            let delta = get_span(replacement.loc()).columns - get_span(existing.loc()).columns;
            if delta != 0 {
                record_inline_table_comment_delta(&container, &row, delta);
            }
        }

        let replacement = self.regenerate_inline_replacement(&existing, &replacement, path)?;
        replace(&doc, &parent, &existing, &replacement)?;
        if replacement.is_inline() {
            if replacement.is_inline_array() {
                self.replaced_arrays.push(replacement.clone());
            }
            self.flush();
            normalize_generated_inline_container_rows(&replacement, self.format.indent_width)?;
            self.replaced_containers.push((parent.clone(), replacement.clone()));
        }
        if parent.is_document() && existing.is_kv() && replacement.is_section() {
            sink_table(&doc, &replacement)?;
        }
        Ok(())
    }

    /// `[a.b.c]` becomes a value (or an array of tables): writes it anew from the caller's value. Answers whether it
    /// could.
    fn replace_table(&mut self, existing: &Node, path: &[PathPart]) -> Result<bool> {
        let doc = self.doc.clone();
        let Some(value) = self.updated_value(path)? else { return Ok(false) };
        let key = existing.path();
        let Some((name, parent_key)) = key.split_last() else { return Ok(false) };
        let container = match find_structural_parent(&doc, existing) {
            Some(container) => container,
            None => find_parent(&doc, path)?,
        };
        if container.is_document() {
            self.remove_sections_below(&key, existing)?;
        }

        let fresh = parse_js(&single(name.clone(), value), self.format)?.items();
        let Some((first, rest)) = fresh.split_first() else { return Ok(false) };
        if parent_key.is_empty() || first.is_section() {
            self.replace_section(first, parent_key, existing, &container)?;
        } else if items_by_key(&doc, parent_key).iter().any(Node::is_kv) {
            self.extend_key_and_replace(first, parent_key, existing, &container)?;
            self.eligible.insert(first.id);
        } else {
            let survivor =
                doc.items().into_iter().find(|n| n != existing && n.is_section() && n.path()[..] == *parent_key);
            match survivor {
                Some(section) => {
                    insert(&doc, &section, first)?;
                    remove_member(&doc, &container, existing)?;
                    self.eligible.insert(first.id);
                }
                None => self.replace_with_parent_section(first, parent_key, existing, &container)?,
            }
        }
        // An array of tables brings a section per entry.
        let mut previous = first;
        for entry in rest {
            if !parent_key.is_empty() {
                extend_section_key(entry, parent_key);
            }
            insert_at(&doc, &container, entry, container.index_of(previous).map_or(0, |i| i + 1))?;
            self.eligible.insert(entry.id);
            previous = entry;
        }
        Ok(true)
    }

    /// The same for an entry of `[[a.b.c]]` or the whole array.
    fn replace_table_array(&mut self, existing: &Node, path: &[PathPart]) -> Result<bool> {
        let doc = self.doc.clone();
        let key = existing.path();
        // The index of an entry is no part of the array's key.
        let array_path = if path.last().is_some_and(|p| p.as_index().is_some()) { parent_of(path) } else { path };
        let value = match array_path {
            [] => None,
            _ => self.updated_value(array_path)?,
        };
        let (Some(value), Some((name, parent_key))) = (value, key.split_last()) else { return Ok(false) };
        let container = match find_structural_parent(&doc, existing) {
            Some(container) => container,
            None => find_parent(&doc, path)?,
        };
        let mixed = value.as_array().is_some_and(|array| !array.iter().all(TomlValue::is_table));
        let fresh = parse_js(&single(name.clone(), value), self.format)?.items();
        let Some(first) = fresh.first() else { return Ok(false) };
        if mixed {
            // The whole array is in the new value: the other entries go.
            self.remove_sections_below(&key, existing)?;
        }

        if parent_key.is_empty() || first.is_section() {
            self.replace_section(first, parent_key, existing, &container)?;
            return Ok(true);
        }
        let sections = if container.is_document() { container.items() } else { Vec::new() };
        if let Some(section) = sections.into_iter().find(|n| n.is_table() && n.path()[..] == *parent_key) {
            let row = section.items().into_iter().find(|row| row.is_kv() && row.path() == first.path());
            match row {
                Some(row) => replace(&doc, &section, &row, first)?,
                None => insert(&doc, &section, first)?,
            }
            remove_member(&doc, &container, existing)?;
            self.eligible.insert(section.id);
        } else if items_by_key(&doc, parent_key).iter().any(Node::is_kv) {
            self.extend_key_and_replace(first, parent_key, existing, &container)?;
            self.eligible.insert(first.id);
        } else {
            self.replace_with_parent_section(first, parent_key, existing, &container)?;
        }
        Ok(true)
    }

    /// Removes the other sections whose key is or extends `key`: they would define it again.
    fn remove_sections_below(&self, key: &[String], keep: &Node) -> Result<()> {
        for section in items_by_key(&self.doc, key).iter().filter(|n| *n != keep && n.is_section()) {
            remove_member(&self.doc, &self.doc, section)?;
        }
        Ok(())
    }

    /// Puts a new section, or the value of a root key, in the place of `existing`.
    fn replace_section(
        &mut self,
        fresh: &Node,
        parent_key: &[String],
        existing: &Node,
        container: &Node,
    ) -> Result<()> {
        if !parent_key.is_empty() {
            extend_section_key(fresh, parent_key);
        }
        replace(&self.doc, container, existing, fresh)?;
        self.eligible.insert(fresh.id);
        if parent_key.is_empty() {
            // Not inside the section before it.
            hoist_root_key_value(&self.doc, fresh)?;
        }
        Ok(())
    }

    /// Puts `[parent]` with the one row in the place of `existing`.
    fn replace_with_parent_section(
        &mut self,
        row: &Node,
        parent_key: &[String],
        existing: &Node,
        container: &Node,
    ) -> Result<()> {
        let table = generate_table(parent_key, self.upper());
        self.materialised.insert(table.id);
        insert_at(&self.doc, &table, row, 0)?;
        replace(&self.doc, container, existing, &table)?;
        self.eligible.insert(table.id);
        Ok(())
    }
}
