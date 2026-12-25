//! Port of `find-by-path.ts`: resolves a data path to the node that holds it.
use crate::cst::Node;
use rt_core::{Error, Result};
use std::collections::HashMap;
use std::fmt;

/// One segment of a data path; a table key `"0"` never equals the array index 0.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) enum PathPart {
    Key(String),
    Index(usize),
}
impl fmt::Display for PathPart {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Key(k) => f.write_str(k),
            Self::Index(i) => write!(f, "{i}"),
        }
    }
}
impl PathPart {
    pub fn as_key(&self) -> Option<&str> {
        if let Self::Key(k) = self { Some(k) } else { None }
    }
    pub fn as_index(&self) -> Option<usize> {
        if let Self::Index(i) = self { Some(*i) } else { None }
    }
}

pub(crate) type Path = Vec<PathPart>;

/// `path.join(separator)`.
pub(crate) fn join_path(path: &[PathPart]) -> String {
    path.iter().map(ToString::to_string).collect::<Vec<_>>().join(".")
}

pub(crate) fn key_to_path(key: &[String]) -> Path {
    key.iter().cloned().map(PathPart::Key).collect()
}

fn starts_with(path: &[PathPart], key: &[PathPart]) -> bool {
    path.starts_with(key)
}

pub(crate) fn find_by_path(node: &Node, path: &[PathPart]) -> Result<Node> {
    try_find_by_path(node, path).ok_or_else(|| Error::new(format!("Node not found at {}", join_path(path))))
}

pub(crate) fn try_find_by_path(node: &Node, path: &[PathPart]) -> Option<Node> {
    if path.is_empty() {
        if node.is_inline_item() && node.it().is_kv() {
            return node.item();
        }
        return Some(node.clone());
    }
    if node.is_kv() {
        return try_find_by_path(&node.v(), path);
    }
    if !node.has_items() {
        return None;
    }
    let mut indexes: HashMap<Vec<String>, usize> = HashMap::new();
    // A key longer than the path only matches when no exact match exists elsewhere in the container.
    let mut prefix_candidate: Option<Node> = None;
    let items = node.items();
    for (item_index, item) in items.iter().enumerate() {
        let inline_kv = item.is_inline_item().then(|| item.it()).filter(Node::is_kv);
        let mut key: Path = Vec::new();
        if item.is_kv() || item.is_table() {
            key = key_to_path(&item.path());
        } else if item.is_table_array() {
            let parts = item.path();
            let next = indexes.entry(parts.to_vec()).or_insert(0);
            key = key_to_path(&parts);
            key.push(PathPart::Index(*next));
            *next += 1;
        } else if let Some(kv) = &inline_kv {
            key = key_to_path(&kv.path());
        } else if item.is_inline_item() {
            key.push(PathPart::Index(item_index));
        }

        if !key.is_empty() && starts_with(path, &key) {
            let remaining = &path[key.len()..];
            let found = if node.is_document() && item.is_table_array() && !remaining.is_empty() {
                // Sub-tables and sub-arrays of this entry are its siblings in the document: everything up to the
                // next entry with the same key belongs to it.
                let aot_key = item.path();
                let scope = items.get(item_index + 1..).unwrap_or(&[]);
                let end = scope.iter().position(|s| s.is_table_array() && s.path() == aot_key).unwrap_or(scope.len());
                find_by_path_in_aot_scope(item, remaining, &aot_key, &scope[..end])
            } else if let Some(kv) = &inline_kv {
                if path.len() == key.len() { Some(item.clone()) } else { try_find_by_path(&kv.v(), remaining) }
            } else if item.is_inline_item() && path.len() > key.len() {
                try_find_by_path(&item.it(), remaining)
            } else {
                try_find_by_path(item, remaining)
            };
            if found.is_some() {
                return found;
            }
        } else if (item.is_kv() || inline_kv.is_some())
            && key.len() > path.len()
            && starts_with(&key, path)
            && prefix_candidate.is_none()
        {
            prefix_candidate = Some(item.clone());
        }
    }
    prefix_candidate
}

/// Resolves `remaining` within one `[[entry]]`: its own items first, then the document items in its scope.
fn find_by_path_in_aot_scope(
    entry: &Node,
    remaining: &[PathPart],
    entry_key: &[String],
    scoped_items: &[Node],
) -> Option<Node> {
    if let Some(found) = try_find_by_path(entry, remaining) {
        return Some(found);
    }
    let mut indexes: HashMap<Vec<String>, usize> = HashMap::new();
    for item in scoped_items {
        if !item.is_section() {
            continue;
        }
        let full = item.path();
        if full.len() <= entry_key.len() || !full.starts_with(entry_key) {
            continue;
        }
        let relative = &full[entry_key.len()..];
        let mut key = key_to_path(relative);
        if item.is_table_array() {
            let next = indexes.entry(relative.to_vec()).or_insert(0);
            key.push(PathPart::Index(*next));
            *next += 1;
        }
        if starts_with(remaining, &key) {
            if let Some(found) = try_find_by_path(item, &remaining[key.len()..]) {
                return Some(found);
            }
        }
    }
    None
}

pub(crate) fn find_parent(node: &Node, path: &[PathPart]) -> Result<Node> {
    let mut parent_path = path;
    while let Some((_, rest)) = parent_path.split_last() {
        parent_path = rest;
        if let Some(parent) = try_find_by_path(node, parent_path) {
            return Ok(parent);
        }
    }
    Err(Error::new(format!("Parent not found for {}", join_path(path))))
}
