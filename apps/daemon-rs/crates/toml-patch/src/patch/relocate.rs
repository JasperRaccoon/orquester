//! Port of `patch.ts`, the `Move` and `Rename` branches of `applyChanges`.
use super::apply::{Patcher, items_by_prefix};
use super::key_has_prefix;
use super::preserve::{preserve_dotted_key_spacing, preserve_escaped_key_raw, set_raw_and_end};
use crate::comment_ownership::{Group, move_inline_element, resolve_groups};
use crate::cst::Node;
use crate::diff::Move;
use crate::find_by_path::{PathPart, find_by_path};
use crate::js::len16;
use crate::location::span;
use crate::writer::{
    InsertOptions, add_exit_offset, insert_with, recalc_container_end, remove, replace, shift_node, shift_node_with,
};
use rt_core::{Error, Result};

/// The parser keeps the comments between two `[[x]]` headers as trailing items of the first; this moves them out, so
/// that they can go with the entry they introduce.
fn normalize_aot_entry_comments(document: &Node) {
    let mut i = 0;
    while let Some(section) = document.at(i) {
        i += 1;
        let Some(next) = document.at(i).filter(|n| section.is_section() && n.is_table_array()) else { continue };
        if !next.path().starts_with(&section.path()) {
            continue;
        }
        let comments = {
            let mut items = section.items_mut();
            let keep = items.iter().rposition(|item| !item.is_comment()).map_or(0, |last| last + 1);
            items.split_off(keep)
        };
        if !comments.is_empty() {
            document.items_mut().splice(i..i, comments);
            recalc_container_end(&section);
        }
    }
}

/// The comment lines a group starts with.
fn has_leading_comment(group: Option<&Group>, member: &Node) -> bool {
    group.and_then(|g| g.items.first()).is_some_and(|first| first != member && first.is_comment())
}

impl Patcher<'_> {
    pub fn relocate(&mut self, change: &Move) -> Result<()> {
        if change.key.is_some() {
            // Object keys are put in order at the very end.
            self.object_moves.push(change.clone());
            return Ok(());
        }
        let Some(mut parent) = self.find(&change.path) else { return self.move_aot_entry(change) };
        if parent.has_item() {
            parent = parent.it();
        }
        if parent.is_kv() {
            parent = parent.v();
        }
        // The index counts elements that a reordered remove has already taken: nothing left to move.
        match parent.at(change.from) {
            Some(node) => move_inline_element(&self.doc, &parent, &node, change.to),
            None => Ok(()),
        }
    }

    /// Moves a `[[entry]]` with its comments, keeping the blank lines of both places.
    fn move_aot_entry(&mut self, change: &Move) -> Result<()> {
        let doc = self.doc.clone();
        normalize_aot_entry_comments(&doc);
        let entry_path = |index: usize| [&change.path[..], &[PathPart::Index(index)]].concat();
        let entry = find_by_path(&doc, &entry_path(change.from))?;

        let group = resolve_groups(&doc).into_iter().find(|g| g.member.as_ref() == Some(&entry));
        let moved = group.as_ref().map_or_else(|| vec![entry.clone()], |g| g.items.clone());
        let lines: Vec<(i64, i64)> = moved.iter().map(|item| (item.start().line, item.end().line)).collect();
        let (first_line, last_line) = (lines.first().map_or(0, |l| l.0), lines.last().map_or(0, |l| l.1));
        let first_index = moved.first().and_then(|first| doc.index_of(first)).unwrap_or(0);
        // The gap to what follows, or for the last entry the one above it.
        let gap_after = doc
            .items_ref()
            .iter()
            .find(|item| item.start().line > last_line)
            .map(|item| item.start().line - last_line)
            .or_else(|| first_index.checked_sub(1).and_then(|i| doc.at(i)).map(|b| first_line - b.end().line));

        let member_index = moved.iter().position(|item| *item == entry).unwrap_or(0);
        for (i, item) in moved.iter().enumerate() {
            let Some(at) = doc.index_of(item) else { continue };
            if i <= member_index {
                remove(&doc, &doc, item, None)?;
            } else {
                doc.items_mut().remove(at);
            }
        }

        let commented_source = has_leading_comment(group.as_ref(), &entry);
        let target = self.find(&entry_path(change.to));
        let mut commented_target = false;
        let mut to_index = doc.len();
        if let Some(target) = target {
            let group = resolve_groups(&doc).into_iter().find(|g| g.member.as_ref() == Some(&target));
            commented_target = has_leading_comment(group.as_ref(), &target);
            let anchor =
                group.and_then(|g| g.items.into_iter().next()).filter(|_| commented_target && commented_source);
            to_index = doc.index_of(&anchor.unwrap_or(target)).unwrap_or(to_index);
        }
        let previous_end = to_index.checked_sub(1).and_then(|i| doc.at(i)).map_or(0, |n| n.end().line);
        let target_line = doc.at(to_index).map(|n| n.start().line);

        // Blank lines other than the usual ones are given when both entries have comments, or when a comment without an
        // owner is right before the insertion point.
        let keep_spacing = commented_source && (commented_target || (to_index > 0 && to_index < doc.len()));
        for (i, item) in moved.iter().enumerate() {
            let index = to_index + i;
            let mut leading_lines = None;
            if keep_spacing && index > 0 {
                let leading = match (i, target_line) {
                    (0, Some(line)) => line - previous_end,
                    (0, None) => first_line - previous_end,
                    _ => lines[i].0 - lines[i - 1].1,
                };
                leading_lines = Some(leading).filter(|lines| *lines != if item.is_section() { 2 } else { 1 });
            }
            insert_with(&doc, &doc, item, InsertOptions { index: Some(index), leading_lines, ..Default::default() })?;
        }

        if let (Some(gap), Some(last)) = (gap_after, moved.last()) {
            self.flush();
            let items = doc.items();
            let after = items.get(doc.index_of(last).map_or(0, |i| i + 1)..).unwrap_or(&[]);
            if let Some(next) = after.first() {
                let delta = gap - (next.start().line - last.end().line);
                if delta != 0 {
                    for item in after {
                        shift_node(item, span(delta, 0))?;
                    }
                }
            }
        }
        Ok(())
    }

    /// Renames one segment of a key in place.
    fn rename_segment(&self, key: &Node, segment: usize, to: &str) {
        let mut parts = key.parts().to_vec();
        if let Some(part) = parts.get_mut(segment) {
            *part = to.to_owned();
        }
        let raw = preserve_escaped_key_raw(&key.raw(), &parts, self.upper());
        key.set_parts(parts);
        set_raw_and_end(key, &raw);
    }

    pub fn rename(&mut self, path: &[PathPart], from: &str, to: &str) -> Result<()> {
        let doc = self.doc.clone();
        let with = |name: &str| [path, &[PathPart::Key(name.to_owned())]].concat();
        let source = with(from);
        let existing = self.find(&source);
        if existing.is_none() {
            // A segment inside the key of a single section: `a` of `[a.b]`.
            if let [section] = &items_by_prefix(&doc, &source)[..]
                && section.is_section()
            {
                let key = section.k().it();
                let raw = key.raw();
                self.rename_segment(&key, source.len() - 1, to);
                preserve_dotted_key_spacing(&key, &raw);
                return Ok(());
            }
        }
        let unwrap = |node: Node| if node.has_item() { node.it() } else { node };
        let existing = match existing {
            Some(existing) => unwrap(existing),
            None => unwrap(find_by_path(&doc, &source)?),
        };
        let replacement = unwrap(find_by_path(&self.updated, &with(to))?);
        // A key-value has its key itself, a section a header around it.
        let (Some(holder), Some(new_holder)) = (existing.key(), replacement.key()) else {
            return Err(Error::type_error("Cannot read properties of undefined (reading 'type')"));
        };
        let (key, new_key) = (unwrap(holder.clone()), unwrap(new_holder));
        let parts = key.parts();

        if parts.len() != new_key.parts().len() {
            // One segment of a longer key: replacing the key would lose the others.
            if existing.is_section() && replacement.is_kv() && key_has_prefix(&parts, &source) {
                let raw = key.raw();
                self.rename_segment(&key, source.len() - 1, to);
                preserve_dotted_key_spacing(&key, &raw);
                return Ok(());
            }
            let tail = source.len().checked_sub(parts.len()).and_then(|at| source.get(at..));
            if existing.is_kv() && replacement.is_kv() && tail.is_some_and(|tail| key_has_prefix(&parts, tail)) {
                let old = len16(&key.raw());
                self.rename_segment(&key, parts.len() - 1, to);
                // A shorter key leaves its gap before the `=`, as an aligned one has.
                let delta = len16(&key.raw()) - old;
                if delta > 0 {
                    existing.equals.set(existing.equals.get() + delta);
                    shift_node_with(&existing.v(), span(0, delta), true, false)?;
                    add_exit_offset(&doc, &existing.v(), span(0, delta));
                }
                return Ok(());
            }
            return Err(Error::new(format!(
                "Cannot rename \"{}\" to \"{}\": the replacement key has {} segment(s) where the existing key has {}, so \
                 one cannot be substituted for the other.",
                key.raw(),
                new_key.raw(),
                new_key.parts().len(),
                parts.len()
            )));
        }

        new_key.set_raw(&preserve_escaped_key_raw(&key.raw(), &new_key.parts(), self.upper()));
        preserve_dotted_key_spacing(&new_key, &key.raw());
        set_raw_and_end(&new_key, &new_key.raw());
        let owner = if holder.has_item() { holder } else { existing };
        replace(&doc, &owner, &key, &new_key)
    }
}
