//! Port of `patch.ts`: turns the difference between a document and an updated value into edits of its syntax tree.
//! `add`, `edit`, `remove` and `relocate` hold the branches of `applyChanges`, `structural` the replacements whose node
//! kind changes, `preserve` what a new value keeps of the old one's spelling.
mod add;
mod apply;
mod edit;
mod preserve;
mod relocate;
mod remove;
mod structural;

use crate::comment_alignment::normalize_inline_comment_alignment;
use crate::cst::{Node, NodeSet};
use crate::cst_source::{ParentLinks, attach_sources};
use crate::decode_utf8::{UTF8_BOM, strip_leading_bom};
use crate::diff::{Change, DiffOptions, diff};
use crate::find_by_path::{Path, PathPart, try_find_by_path};
use crate::js::warn;
use crate::location::{Location, zero};
use crate::parse_js::parse_js;
use crate::parse_toml::Blocks;
use crate::to_js::{ParseOptions, items_to_js};
use crate::to_toml::{to_toml, to_toml_cursor};
use crate::toml_format::{FormatArg, NewLine, TomlFormat};
use crate::utils::{dates_equal, same_number};
use crate::value::{TomlTable, TomlValue};
use rt_core::Result;
use std::rc::Rc;

/// Which options the caller spelled out, as opposed to those detected in the document.
#[derive(Clone, Copy)]
pub(crate) struct Explicit {
    pub indent_width: bool,
    pub trailing_comma: bool,
}
impl Explicit {
    pub fn of(format: &FormatArg) -> Self {
        match format {
            FormatArg::Full(_) => Self { indent_width: true, trailing_comma: true },
            FormatArg::Partial(p) => {
                Self { indent_width: p.indent_width.is_some(), trailing_comma: p.trailing_comma.is_some() }
            }
        }
    }
}

pub(crate) fn patch_text(existing: &str, updated: &TomlTable, format: FormatArg) -> Result<String> {
    let _links = ParentLinks::start();
    let source = Rc::new(strip_leading_bom(existing).encode_utf16().collect::<Vec<u16>>());
    let mut blocks = Blocks::new(&source);
    let items = blocks.by_ref().collect::<Result<Vec<Node>>>()?;
    attach_sources(&items, &source);

    let explicit = Explicit::of(&format);
    let fmt = format.resolve(|| TomlFormat::auto_detect_with(existing, Some(&items)));
    if blocks.newlines().mixed {
        warn(&format!(
            "toml-patch: Mixed line endings detected. Line endings in the output will be normalized to {}",
            if fmt.new_line == NewLine::CrLf { "CRLF" } else { "LF" }
        ));
    }
    let toml = patch_cst(items, updated, &fmt, explicit)?;
    Ok(if fmt.leading_bom { format!("{UTF8_BOM}{toml}") } else { toml })
}

/// `resolveTomlFormat({ ...format, <changes> }, format)`.
pub(crate) fn derive(format: &TomlFormat, change: impl FnOnce(&mut TomlFormat)) -> TomlFormat {
    let mut derived = format.clone();
    change(&mut derived);
    if derived.use_tabs_for_indentation {
        derived.indent_width = 1;
    }
    derived
}

/// `value?.[a]?.[b]…`.
pub(crate) fn value_at<'a>(root: &'a TomlTable, path: &[PathPart]) -> Option<&'a TomlValue> {
    let (first, rest) = path.split_first()?;
    let mut node = root.get(&first.to_string())?;
    for part in rest {
        node = match (node, part) {
            (TomlValue::Table(t), part) => t.get(&part.to_string())?,
            (TomlValue::Array(a), PathPart::Index(i)) => a.get(*i)?,
            (TomlValue::Array(a), PathPart::Key(k)) => a.get(k.parse::<usize>().ok()?)?,
            _ => return None,
        };
    }
    Some(node)
}

/// `{ [key]: value }`.
pub(crate) fn single(key: impl Into<String>, value: TomlValue) -> TomlTable {
    let mut table = TomlTable::new();
    table.insert(key, value);
    table
}

/// Whether `key` starts with `prefix`, whose array indices never match.
pub(crate) fn key_has_prefix(key: &[String], prefix: &[PathPart]) -> bool {
    key.len() >= prefix.len() && key.iter().zip(prefix).all(|(k, p)| p.as_key() == Some(k))
}

/// The root keys in the order asked for: generating the document hoists tables below plain keys, which a throwaway
/// document without sections does not.
fn apply_requested_root_key_order(
    updated: &TomlTable,
    updated_js: TomlTable,
    format: &TomlFormat,
) -> Result<TomlTable> {
    let unhoisted = parse_js(updated, &derive(format, |f| f.inline_table_start = 0))?;
    let order = items_to_js(&unhoisted.items(), &[], ParseOptions::default())?;
    let mut reordered = TomlTable::new();
    for key in order.keys().chain(updated_js.keys()) {
        if let Some(value) = updated_js.get(key).filter(|_| !reordered.contains_key(key)) {
            reordered.insert(key.clone(), value.clone());
        }
    }
    Ok(reordered)
}

/// Must run inside a [`ParentLinks`] scope; `items` need their sources attached.
pub(crate) fn patch_cst(
    items: Vec<Node>,
    updated: &TomlTable,
    format: &TomlFormat,
    explicit: Explicit,
) -> Result<String> {
    let mut end = zero();
    for item in &items {
        if (item.end().line, item.end().column) > (end.line, end.column) {
            end = item.end();
        }
    }
    let options = ParseOptions::default();
    let existing_js = items_to_js(&items, &[], options)?;
    let document = Node::document(Location { start: zero(), end }, items);
    document.root_indent_width.set(Some(format.indent_width));

    // Deeper sections would split nested inline tables off, and the diff would only see the empty parent.
    let diffing = derive(format, |f| f.inline_table_start = f.inline_table_start.min(1));
    let updated_document = parse_js(updated, &diffing)?;
    let mut updated_js = items_to_js(&updated_document.items(), &[], options)?;
    if format.update_order {
        updated_js = apply_requested_root_key_order(updated, updated_js, &diffing)?;
    } else if tables_equal(&existing_js, &updated_js)? {
        return to_toml(&document.items(), format);
    }
    let changes = diff(
        &TomlValue::Table(existing_js),
        &TomlValue::Table(updated_js.clone()),
        &[],
        DiffOptions { update_order: format.update_order, order_source: Some(updated) },
    )?;
    let changes = reorder(coalesce_structural_replacements(&document, &updated_js, changes));
    if changes.is_empty() {
        return to_toml(&document.items(), format);
    }

    // The nodes that were there before the patch: one it adds must not adopt the comments above it when keys are
    // reordered, one that stands in for an old entry may.
    let mut eligible = NodeSet::new();
    walk(&document, &mut |node| {
        eligible.insert(node.id);
    });
    apply::Patcher::new(document.clone(), updated_document, format, eligible, updated, explicit).run(&changes)?;
    let toml = to_toml_cursor(&document.items(), format)?;
    Ok(normalize_inline_comment_alignment(&document, toml, format))
}

/// `traverse`: every node, parents first.
pub(crate) fn walk(node: &Node, visit: &mut dyn FnMut(&Node)) {
    visit(node);
    for child in [node.key(), node.value(), node.item()].into_iter().flatten().chain(node.items()) {
        walk(&child, visit);
    }
}

/// Same data in any key order; false for a non-finite number, which the diff has to look at.
fn values_equal(a: &TomlValue, b: &TomlValue) -> Result<bool> {
    Ok(match (a, b) {
        (TomlValue::Number(a), TomlValue::Number(b)) => a.is_finite() && b.is_finite() && same_number(*a, *b),
        (TomlValue::Date(a), TomlValue::Date(b)) => dates_equal(a, b)?,
        (TomlValue::Table(a), TomlValue::Table(b)) => tables_equal(a, b)?,
        (TomlValue::Array(a), TomlValue::Array(b)) => {
            if a.len() != b.len() {
                return Ok(false);
            }
            for (a, b) in a.iter().zip(b) {
                if !values_equal(a, b)? {
                    return Ok(false);
                }
            }
            true
        }
        (a, b) => a == b,
    })
}
fn tables_equal(a: &TomlTable, b: &TomlTable) -> Result<bool> {
    if a.len() != b.len() {
        return Ok(false);
    }
    for (key, a) in a {
        match b.get(key) {
            Some(b) if values_equal(a, b)? => {}
            _ => return Ok(false),
        }
    }
    Ok(true)
}

/// `path.slice(0, -1)`.
pub(crate) fn parent_of(path: &[PathPart]) -> &[PathPart] {
    path.split_last().map_or(&[], |(_, parent)| parent)
}

/// Puts the removes of one array in descending order, so that each index is still valid when its turn comes. An add to
/// or a move within the same array is a barrier: a remove after it counts in shifted coordinates, unless it is marked
/// as referring to the original array.
fn reorder(mut changes: Vec<Change>) -> Vec<Change> {
    let mut i = 0;
    'outer: while i < changes.len() {
        let Change::Remove { path, source } = &changes[i] else {
            i += 1;
            continue;
        };
        let (path, source) = (path.clone(), *source);
        let prefix = parent_of(&path);
        let index = path.last().and_then(PathPart::as_index);
        for j in i + 1..changes.len() {
            let promote = match &changes[j] {
                Change::Add { path: next, .. } => {
                    if next.last().and_then(PathPart::as_index).is_none() || parent_of(next) != prefix {
                        continue;
                    }
                    let later =
                        changes.iter().enumerate().skip(j + 1).find(
                            |(_, c)| matches!(c, Change::Remove { path: p, source: true } if parent_of(p) == prefix),
                        );
                    match later.filter(|_| source) {
                        Some((k, _)) => k,
                        None => break,
                    }
                }
                Change::Move(m) if m.key.is_none() => {
                    if m.path == prefix {
                        break;
                    }
                    continue;
                }
                Change::Remove { path: next, .. } => {
                    let next_index = next.last().and_then(PathPart::as_index);
                    if index.is_none() || next_index <= index || parent_of(next) != prefix {
                        continue;
                    }
                    j
                }
                _ => continue,
            };
            let change = changes.remove(promote);
            changes.insert(i, change);
            i = 0;
            continue 'outer;
        }
        i += 1;
    }
    changes
}

/// Merges changes that only make sense together into one `Edit` of their parent, which is then rebuilt whole.
fn coalesce_structural_replacements(original: &Node, updated_js: &TomlTable, changes: Vec<Change>) -> Vec<Change> {
    let mut consumed = vec![false; changes.len()];
    let mut edits: Vec<Change> = Vec::new();
    let add_or_remove = |c: &Change| c.is_add() || c.is_remove();

    // The old and the new children of a parent that only exists through longer keys (`[a.b]` becoming `a = { x = 1 }`):
    // added one by one they would lose the parent.
    let mut groups: Vec<(&[PathPart], Vec<usize>)> = Vec::new();
    for (i, change) in changes.iter().enumerate().filter(|(_, c)| add_or_remove(c) && c.path().len() > 1) {
        let parent = parent_of(change.path());
        match groups.iter_mut().find(|(p, _)| *p == parent) {
            Some((_, members)) => members.push(i),
            None => groups.push((parent, vec![i])),
        }
    }
    for (path, members) in groups {
        if members.iter().any(|i| changes[*i].is_remove())
            && members.iter().any(|i| changes[*i].is_add())
            && try_find_by_path(original, path).is_none()
        {
            members.iter().for_each(|i| consumed[*i] = true);
            edits.push(Change::Edit { path: path.to_vec() });
        }
    }

    // Every member of an inline table inside an inline array replaced: one element replacement is safer.
    for i in 0..changes.len() {
        let path = parent_of(changes[i].path());
        if consumed[i] || !add_or_remove(&changes[i]) || path.last().and_then(PathPart::as_index).is_none() {
            continue;
        }
        let Some(table) = try_find_by_path(original, path).filter(Node::is_inline_item).map(|e| e.it()) else {
            continue;
        };
        if !table.is_inline_table() {
            continue;
        }
        let siblings: Vec<usize> = (0..changes.len())
            .filter(|k| !consumed[*k] && add_or_remove(&changes[*k]) && parent_of(changes[*k].path()) == path)
            .collect();
        let mut existing: Vec<String> = table
            .items()
            .iter()
            .filter(|item| item.is_inline_item() && item.it().is_kv())
            .map(|item| item.it().path())
            .filter(|key| key.len() == 1)
            .map(|key| key[0].clone())
            .collect();
        let mut removed: Vec<String> = siblings
            .iter()
            .filter(|k| changes[**k].is_remove())
            .filter_map(|k| changes[*k].path().last().map(ToString::to_string))
            .collect();
        for keys in [&mut existing, &mut removed] {
            keys.sort();
            keys.dedup();
        }
        if removed.is_empty() || !siblings.iter().any(|k| changes[*k].is_add()) || existing != removed {
            continue;
        }
        siblings.iter().for_each(|k| consumed[*k] = true);
        edits.push(Change::Edit { path: path.to_vec() });
    }

    // An array of tables becoming an array that also holds other values: its entries are document sections, which
    // cannot be edited into elements. A single edit is left to the regular path, which keeps the parent's header.
    let mut prefixes: Vec<Path> = Vec::new();
    for (i, change) in changes.iter().enumerate() {
        let prefix = parent_of(change.path());
        if consumed[i]
            || change.is_move()
            || change.is_rename()
            || prefix.is_empty()
            || change.path().last().and_then(PathPart::as_index).is_none()
            || prefixes.iter().any(|p| p == prefix)
        {
            continue;
        }
        let mut first = prefix.to_vec();
        first.push(PathPart::Index(0));
        if try_find_by_path(original, &first).is_some_and(|n| n.is_table_array()) {
            prefixes.push(prefix.to_vec());
        }
    }
    for prefix in prefixes {
        let Some(TomlValue::Array(value)) = value_at(updated_js, &prefix) else { continue };
        if value.iter().all(TomlValue::is_table) {
            continue;
        }
        let elements: Vec<usize> = (0..changes.len())
            .filter(|i| {
                let c = &changes[*i];
                !consumed[*i]
                    && !c.is_move()
                    && !c.is_rename()
                    && c.path().len() > prefix.len()
                    && c.path().starts_with(&prefix)
            })
            .collect();
        if elements.len() < 2 {
            continue;
        }
        elements.iter().for_each(|i| consumed[*i] = true);
        edits.push(Change::Edit { path: prefix });
    }

    let mut kept = consumed.into_iter();
    let mut result: Vec<Change> = changes.into_iter().filter(|_| !kept.next().unwrap_or(false)).collect();
    result.extend(edits);
    result
}
