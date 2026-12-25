//! Port of `patch.ts`, the replacements that change what kind of node holds a key: a table that becomes a value, a
//! value that becomes a table, an array of tables that becomes `[]`.
use super::apply::{Patcher, first_section_index, items_by_key, items_by_prefix};
use super::preserve::{extend_key, json_key_raw};
use super::{derive, single};
use crate::comment_ownership::remove_member;
use crate::cst::Node;
use crate::find_by_path::{PathPart, key_to_path, try_find_by_path};
use crate::formatter::{calculate_table_depth, post_inline_item_removal_adjustment};
use crate::generate::{generate_key_value, generate_table, key_to_raw};
use crate::parse_js::parse_js;
use crate::parse_toml::parse_all;
use crate::to_toml::to_toml;
use crate::toml_format::TomlFormat;
use crate::value::{TomlTable, TomlValue};
use crate::writer::{apply_writes, insert, insert_at, remove, replace};
use rt_core::{Error, Result};

/// The nodes of a value as they stand in a document of its own, which gives them clean positions.
fn round_trip(value: &TomlTable, format: &TomlFormat) -> Result<Vec<Node>> {
    let toml = to_toml(&parse_js(value, format)?.items(), format)?;
    parse_all(&toml.encode_utf16().collect::<Vec<u16>>())
}

/// A value node with clean positions, always inline: a section would only hand back its first member.
pub(super) fn regenerate_value(value: &TomlValue, format: &TomlFormat) -> Result<Option<Node>> {
    let inline = derive(format, |f| f.inline_table_start = 0);
    let fresh = round_trip(&single("__tmp__", value.clone()), &inline)?;
    let Some(first) = fresh.first() else { return Ok(None) };
    let row = if first.is_table() { first.at(0) } else { Some(first.clone()) };
    Ok(row.filter(Node::is_kv).map(|row| row.v()))
}

/// `value` below `path`: `{ a: { b: value } }`.
fn nest(path: &[PathPart], value: TomlValue) -> TomlTable {
    let mut nested = value;
    for part in path.iter().rev() {
        nested = TomlValue::Table(single(part.to_string(), nested));
    }
    nested.into_table().unwrap_or_default()
}

/// Moves a root table below the root key-values after it, which its header would capture.
pub(super) fn sink_table(document: &Node, table: &Node) -> Result<()> {
    let items = document.items();
    let Some(at) = document.index_of(table) else { return Ok(()) };
    let target = items.iter().skip(at + 1).position(Node::is_section).map_or(items.len(), |i| i + at + 1);
    if !items[at + 1..target].iter().any(Node::is_kv) {
        return Ok(());
    }
    // The insert below measures against positions that are pending until now.
    apply_writes(document);
    remove(document, document, table, None)?;
    insert_at(document, document, table, target - 1)
}

fn move_rows_to_section(document: &Node, table: &Node, inline: &Node) -> Result<()> {
    for row in inline.items().iter().filter(|row| row.is_inline_item() && row.it().is_kv()) {
        insert(document, table, &row.it())?;
    }
    Ok(())
}

/// Takes the inline tables above the configured depth out of a section, as sections of their own.
pub(super) fn convert_nested_inline_tables(table: &Node, document: &Node, format: &TomlFormat) -> Result<Vec<Node>> {
    fn process(table: &Node, document: &Node, format: &TomlFormat, separate: &mut Vec<Node>) -> Result<()> {
        for (index, item) in table.items().iter().enumerate().rev() {
            if !item.is_kv() || !item.v().is_inline_table() {
                continue;
            }
            let key = [&table.path()[..], &item.path()[..]].concat();
            if calculate_table_depth(&key) >= i64::from(format.inline_table_start) {
                continue;
            }
            let section = generate_table(&key, format.escape_sequence_upper_case);
            move_rows_to_section(document, &section, &item.v())?;
            table.items_mut().remove(index);
            post_inline_item_removal_adjustment(table);
            separate.push(section.clone());
            process(&section, document, format, separate)?;
        }
        Ok(())
    }
    let mut separate = Vec::new();
    process(table, document, format, &mut separate)?;
    Ok(separate)
}

/// Adds an inline table to a section as a section of its own.
pub(super) fn convert_to_section(child: &Node, parent: &Node, document: &Node, format: &TomlFormat) -> Result<()> {
    let key = [&parent.path()[..], &child.path()[..]].concat();
    let section = generate_table(&key, format.escape_sequence_upper_case);
    move_rows_to_section(document, &section, &child.v())?;
    insert(document, document, &section)?;
    post_inline_item_removal_adjustment(parent);
    for table in convert_nested_inline_tables(&section, document, format)? {
        insert(document, document, &table)?;
    }
    Ok(())
}

impl Patcher<'_> {
    /// An edit whose old or new node has no single place in its tree: takes the old nodes out and puts a fresh one in.
    pub fn structural_edit(&mut self, path: &[PathPart]) -> Result<()> {
        let Some(value) = self.updated_value(path)? else { return Ok(()) };
        if let Some(at) = path.iter().position(|p| p.as_index().is_some()).filter(|at| *at > 0) {
            let changed: Option<Vec<String>> = path[at + 1..].iter().map(|p| p.as_key().map(str::to_owned)).collect();
            let entry = self.find(&path[..=at]).filter(Node::is_table_array);
            if let (Some(changed), Some(entry)) = (changed, entry) {
                return self.structural_edit_in_entry(&entry, &changed, value);
            }
        }

        let doc = self.doc.clone();
        for node in items_by_prefix(&doc, path) {
            remove(&doc, &doc, &node, None)?;
        }
        let replacement = round_trip(&nest(path, value), self.format)?;
        // Above the first section left, or the value would belong to it. Then it goes in before its neighbours, whose
        // positions are pending until now.
        let index = first_section_index(&doc);
        if index.is_some() {
            self.flush();
        }
        let insert_root = |node: &Node, first: bool| match index.filter(|_| first) {
            Some(index) => insert_at(&doc, &doc, node, index),
            None => insert(&doc, &doc, node),
        };
        // The value may come as several items, e.g. a section and the rows that belong to it.
        let mut first_inserted: Option<Node> = None;
        for (i, item) in replacement.iter().enumerate() {
            // Its key may still be taken by a table that stays: then it only gets the rows.
            let key = item.path();
            let inline = item.is_kv() && item.v().is_inline_table();
            let survivor =
                doc.items().into_iter().find(|t| (item.is_table() || inline) && t.is_table() && t.path() == key);
            let rows: Vec<Node> = if inline {
                item.v().items().iter().map(|row| if row.is_inline_item() { row.it() } else { row.clone() }).collect()
            } else {
                item.items()
            };
            if let Some(survivor) = survivor {
                for row in rows {
                    insert(&doc, &survivor, &row)?;
                }
                first_inserted.get_or_insert(survivor);
                continue;
            }
            // Or by dotted keys or sections below it, which a header or an inline table would clash with.
            let implicit = items_by_key(&doc, &key);
            if (inline && !implicit.is_empty()) || (item.is_table() && implicit.iter().any(Node::is_kv)) {
                for row in rows {
                    if row.is_kv() {
                        let dotted = [&key[..], &row.path()[..]].concat();
                        let raw = json_key_raw(&dotted);
                        extend_key(&row, dotted, &raw)?;
                    }
                    insert_root(&row, i == 0)?;
                    first_inserted.get_or_insert(row);
                }
                continue;
            }
            match first_inserted.as_ref().filter(|first| i > 0 && first.is_table() && item.is_kv()) {
                Some(section) => insert(&doc, section, item)?,
                None => insert_root(item, i == 0)?,
            }
            first_inserted.get_or_insert_with(|| item.clone());
        }
        if let Some(first) = first_inserted {
            if first.is_table() {
                self.materialised.insert(first.id);
            }
            // It stands in for an old entry.
            self.eligible.insert(first.id);
        }
        Ok(())
    }

    /// The same below an entry of an array of tables, whose index no document key has.
    fn structural_edit_in_entry(&mut self, entry: &Node, changed: &[String], value: TomlValue) -> Result<()> {
        let doc = self.doc.clone();
        let full = [&entry.path()[..], changed].concat();
        for node in items_by_key(&doc, &full) {
            remove_member(&doc, &doc, &node)?;
        }
        let rows = entry.items();
        for row in rows.iter().filter(|row| row.is_kv()) {
            let key = row.path();
            if key.len() > changed.len() && key.starts_with(changed) {
                remove_member(&doc, entry, row)?;
            }
        }
        let upsert = |row: &Node| {
            let old = entry.items().into_iter().find(|old| old.is_kv() && old.path() == row.path());
            match old {
                Some(old) => replace(&doc, entry, &old, row),
                None => insert(&doc, entry, row),
            }
        };
        for item in round_trip(&nest(&key_to_path(changed), value), self.format)? {
            if item.is_kv() {
                upsert(&item)?;
            } else if item.is_table() {
                for row in item.items().iter().filter(|row| row.is_kv()) {
                    let dotted = [&item.path()[..], &row.path()[..]].concat();
                    let raw = key_to_raw(&dotted, self.upper());
                    extend_key(row, dotted, &raw)?;
                    upsert(row)?;
                }
            }
        }
        Ok(())
    }

    /// Writes `key = []` for the arrays of tables that lost all their entries.
    pub fn replace_emptied_table_arrays(&self) -> Result<()> {
        if self.emptied.is_empty() {
            return Ok(());
        }
        let doc = &self.doc;
        for path in self.emptied.values() {
            let keys: Vec<String> = path.iter().map(ToString::to_string).collect();
            let empty = |key: &[String]| -> Result<Node> {
                let name = key.last().cloned().unwrap_or_default();
                let array = parse_js(&single(name, TomlValue::Array(Vec::new())), self.format)?;
                match array.at(0) {
                    Some(row) => generate_key_value(key, row.v(), false, true),
                    None => Err(Error::new("No row for an empty array")),
                }
            };
            // Inside the parent entry or table the row has to be relative: a dotted root key would clash with its
            // header.
            let mut host: Option<(Node, usize)> = None;
            if let Some((_, parent)) = path.split_last().filter(|(_, parent)| !parent.is_empty()) {
                let mut entry = parent.to_vec();
                entry.push(PathPart::Index(0));
                host = try_find_by_path(doc, &entry).filter(Node::is_table_array).map(|e| (e, parent.len()));
                if host.is_none() {
                    host = (1..path.len())
                        .rev()
                        .find_map(|len| try_find_by_path(doc, &path[..len]).filter(Node::is_table))
                        .map(|table| (table.clone(), table.path().len()));
                }
            }
            // An insert measures against its neighbours, whose offsets are pending until now.
            self.flush();
            match host {
                Some((host, skip)) => insert(doc, &host, &empty(keys.get(skip..).unwrap_or(&[]))?)?,
                None => match first_section_index(doc) {
                    Some(index) => insert_at(doc, doc, &empty(&keys)?, index)?,
                    None => insert(doc, doc, &empty(&keys)?)?,
                },
            }
        }
        self.flush();
        Ok(())
    }
}
