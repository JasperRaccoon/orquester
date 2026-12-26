//! Port of apps/daemon/src/storage/tree.ts
use super::errors::storage_errors;
use super::types::StorageGuardPort;
use orq_api_5::api_pkg::{
    STORAGE_TREE_DEFAULT_DEPTH, STORAGE_TREE_MAX_DEPTH, StorageAncestor, StorageNode, StorageNodeKind, StorageScanSummary, StorageTreeResponse,
};
use rt::Result;
use std::cell::RefCell;
use std::ops::Deref;
use std::rc::Rc;

/// The entries of a directory too small to keep, folded together ([`ScanNode::smaller`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SmallerEntries {
    pub size: i64,
    pub apparent: i64,
    pub items: i64,
}
impl SmallerEntries {
    /// Counts one more entry in. Sums stop at the largest `i64`: two sparse files can be 8 EiB each, which a JS number holds.
    pub(super) fn add(&mut self, size: i64, apparent: i64, items: i64) {
        self.size = self.size.saturating_add(size);
        self.apparent = self.apparent.saturating_add(apparent);
        self.items = self.items.saturating_add(items);
    }
}

/// A saved scan's pruned tree. Paths are never stored: a node's path is its ancestors' names joined under the volume's mount point, so a
/// rename touches one node and every descendant follows.
#[derive(Debug, Default, PartialEq)]
pub struct ScanNode {
    pub name: String,
    /// Disk usage (hard links counted once).
    pub size: i64,
    pub apparent: i64,
    /// Entries under a directory, itself included (recursive); 1 for a file.
    pub items: i64,
    pub dir: bool,
    /// TS `unreadable?: true`.
    pub unreadable: bool,
    /// Kept entries of a directory, biggest first.
    pub children: Option<Vec<ScanNodeRef>>,
    /// A directory's entries too small to keep, folded together.
    pub smaller: Option<SmallerEntries>,
}

/// A [`ScanNode`] object as JS holds one: a clone is the same node, `borrow()` / `borrow_mut()` reach it. A walk that awaits keeps its
/// nodes this way while a delete or rename edits the tree. Equality compares contents; [`ScanNodeRef::ptr_eq`] is TS's `===`.
#[derive(Clone, Debug, PartialEq)]
pub struct ScanNodeRef(Rc<RefCell<ScanNode>>);
impl ScanNodeRef {
    /// A new node.
    pub fn new(node: ScanNode) -> Self {
        Self(Rc::new(RefCell::new(node)))
    }
    /// Whether both are the same node.
    pub fn ptr_eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }
}
impl From<ScanNode> for ScanNodeRef {
    fn from(node: ScanNode) -> Self {
        Self::new(node)
    }
}
impl Deref for ScanNodeRef {
    type Target = RefCell<ScanNode>;
    fn deref(&self) -> &RefCell<ScanNode> {
        &self.0
    }
}
/// Frees a tree without recursion: an export can nest thousands of directories.
impl Drop for ScanNodeRef {
    fn drop(&mut self) {
        let take = |node: &mut ScanNodeRef| Rc::get_mut(&mut node.0).and_then(|node| node.get_mut().children.take());
        let mut pending = take(self).unwrap_or_default();
        while let Some(mut node) = pending.pop() {
            pending.extend(take(&mut node).unwrap_or_default());
        }
    }
}

/// The latest scan of a volume.
#[derive(Debug, PartialEq)]
pub struct SavedScan {
    pub volume: String,
    pub summary: StorageScanSummary,
    /// The volume root; its `name` is ignored (the volume id names it).
    pub root: ScanNodeRef,
}

/// Response children narrower than this share of the response root fold into `other`.
const MIN_DRAW_SHARE: f64 = 0.0005;
/// At most this many children per directory are returned; the rest fold into `other`.
const MAX_CHILDREN: usize = 150;

pub const UNACCOUNTED_LABEL: &str = "Unaccounted (not readable)";

/// `name` joined under `parent`.
pub fn child_path(parent: &str, name: &str) -> String {
    if parent == "/" { format!("/{name}") } else { format!("{parent}/{name}") }
}

/// Path segments of `path` below `volume`, or `None` when it is not inside it.
pub fn segments_below(volume: &str, path: &str) -> Option<Vec<String>> {
    if path == volume {
        return Some(Vec::new());
    }
    let below = path.strip_prefix(volume)?;
    let below = if volume == "/" { below } else { below.strip_prefix('/')? };
    below.split('/').map(|segment| (!matches!(segment, "" | "." | "..")).then(|| segment.to_owned())).collect()
}

/// [`find_node`]'s answer.
#[derive(Clone, Debug)]
pub struct FoundNode {
    pub node: ScanNodeRef,
    /// The volume root first; empty for the root itself.
    pub ancestors: Vec<ScanNodeRef>,
}

/// The node of `path` with the chain of its ancestors (volume root first), or `None`.
pub fn find_node(scan: &SavedScan, path: &str) -> Option<FoundNode> {
    let mut node = scan.root.clone();
    let mut ancestors = Vec::new();
    for segment in segments_below(&scan.volume, path)? {
        let next = node.borrow().children.iter().flatten().find(|child| child.borrow().name == segment).cloned()?;
        ancestors.push(std::mem::replace(&mut node, next));
    }
    Some(FoundNode { node, ancestors })
}

fn plural(count: i64, one: &str, many: &str) -> String {
    format!("{} {}", rt::intl::to_locale_string(count as f64), if count == 1 { one } else { many })
}

struct QueryContext<'q> {
    guard: &'q dyn StorageGuardPort,
    min_draw_bytes: f64,
}

fn has_children(node: &ScanNode) -> bool {
    node.dir && (node.children.as_ref().is_some_and(|children| !children.is_empty()) || node.smaller.is_some_and(|smaller| smaller.items > 0))
}

fn to_storage_node(node: &ScanNode, name: &str, path: &str, depth_left: i64, context: &QueryContext<'_>) -> StorageNode {
    let kind = if node.dir { StorageNodeKind::Dir } else { StorageNodeKind::File };
    let actions = Some(context.guard.actions_for(path, kind));
    // The guard reads any second level under the workspaces root as a project: a loose file there (`<workspace>/README.md`) is not one.
    let project = context.guard.project_for(path).filter(|project| node.dir || path != project.project_path);
    StorageNode {
        name: name.to_owned(),
        path: path.to_owned(),
        kind,
        size_bytes: node.size,
        apparent_bytes: node.apparent,
        items: node.items,
        unreadable: node.unreadable.then_some(true),
        children: (node.dir && depth_left > 0).then(|| children_of(node, path, depth_left - 1, context)),
        has_children: has_children(node),
        actions,
        project,
    }
}

/// A node with neither children nor actions, standing for several entries of `path` (or for none that is known).
fn synthetic(kind: StorageNodeKind, name: String, path: &str, totals: SmallerEntries) -> StorageNode {
    StorageNode {
        name,
        path: path.to_owned(),
        kind,
        size_bytes: totals.size,
        apparent_bytes: totals.apparent,
        items: totals.items,
        unreadable: None,
        children: None,
        has_children: false,
        actions: None,
        project: None,
    }
}

/// Sorted, size-capped children; whatever is too small to draw folds into one `other`.
fn children_of(node: &ScanNode, path: &str, depth_left: i64, context: &QueryContext<'_>) -> Vec<StorageNode> {
    enum Entry {
        Node(ScanNodeRef),
        Smaller(SmallerEntries),
    }
    impl Entry {
        fn totals(&self) -> SmallerEntries {
            match self {
                Self::Node(node) => {
                    let node = node.borrow();
                    SmallerEntries { size: node.size, apparent: node.apparent, items: node.items }
                }
                Self::Smaller(smaller) => *smaller,
            }
        }
    }
    let mut entries: Vec<Entry> = node.children.iter().flatten().cloned().map(Entry::Node).collect();
    entries.extend(node.smaller.filter(|smaller| smaller.items > 0).map(Entry::Smaller));
    entries.sort_by_key(|entry| std::cmp::Reverse(entry.totals().size));
    let mut cut = entries.iter().take(MAX_CHILDREN).take_while(|entry| entry.totals().size as f64 >= context.min_draw_bytes).count();
    // Folding a single entry would only rename it.
    if entries.len() - cut == 1 {
        cut = entries.len();
    }
    let mut out: Vec<StorageNode> = entries[..cut]
        .iter()
        .map(|entry| match entry {
            Entry::Node(child) => {
                let child = child.borrow();
                to_storage_node(&child, &child.name, &child_path(path, &child.name), depth_left, context)
            }
            Entry::Smaller(smaller) => {
                synthetic(StorageNodeKind::Smaller, plural(smaller.items, "smaller entry", "smaller entries"), path, *smaller)
            }
        })
        .collect();
    let folded = &entries[cut..];
    if !folded.is_empty() {
        let mut totals = SmallerEntries::default();
        for SmallerEntries { size, apparent, items } in folded.iter().map(Entry::totals) {
            totals.add(size, apparent, items);
        }
        out.push(synthetic(StorageNodeKind::Other, plural(folded.len() as i64, "other entry", "other entries"), path, totals));
    }
    out
}

/// What [`subtree`] draws.
#[derive(Clone)]
pub struct SubtreeQuery {
    /// Absolute path; default the volume root.
    pub path: Option<String>,
    /// Levels of children below the root; default `STORAGE_TREE_DEFAULT_DEPTH`, clamped to 1…`STORAGE_TREE_MAX_DEPTH`.
    pub depth: Option<i64>,
    pub guard: Rc<dyn StorageGuardPort>,
}

/// The part of a saved scan the treemap draws. At the volume root, used space the scan could not see is one more child (`unaccounted`),
/// and the root's size includes it, so the map adds up to the disk's used space. Fails with `path_not_found` for a path not in the scan.
pub fn subtree(scan: &SavedScan, query: &SubtreeQuery) -> Result<StorageTreeResponse> {
    let path = query.path.as_deref().unwrap_or(&scan.volume);
    let Some(found) = find_node(scan, path) else { return Err(storage_errors::path_not_found(path).into()) };
    let depth = query.depth.unwrap_or(STORAGE_TREE_DEFAULT_DEPTH).clamp(1, STORAGE_TREE_MAX_DEPTH);
    let at_volume_root = found.ancestors.is_empty();
    let unaccounted = if at_volume_root { scan.summary.unaccounted_bytes } else { 0 };
    let node = found.node.borrow();
    let root_size = node.size.saturating_add(unaccounted);
    let context = QueryContext { guard: &*query.guard, min_draw_bytes: root_size as f64 * MIN_DRAW_SHARE };
    let name = if at_volume_root { &scan.volume } else { &node.name };
    let mut root = to_storage_node(&node, name, path, depth, &context);
    if unaccounted > 0 {
        root.size_bytes = root_size;
        let children = root.children.get_or_insert_default();
        let totals = SmallerEntries { size: unaccounted, apparent: unaccounted, items: 0 };
        let at = children.iter().position(|child| child.size_bytes < unaccounted).unwrap_or(children.len());
        children.insert(at, synthetic(StorageNodeKind::Unaccounted, UNACCOUNTED_LABEL.to_owned(), &scan.volume, totals));
    }
    let mut ancestors: Vec<StorageAncestor> = Vec::new();
    for ancestor in &found.ancestors {
        ancestors.push(match ancestors.last() {
            None => StorageAncestor { name: scan.volume.clone(), path: scan.volume.clone() },
            Some(parent) => {
                let name = ancestor.borrow().name.clone();
                StorageAncestor { path: child_path(&parent.path, &name), name }
            }
        });
    }
    Ok(StorageTreeResponse { volume: scan.volume.clone(), scan: scan.summary.clone(), root, ancestors })
}

/// Puts `moved`, whose size went down, where it now belongs among its siblings.
fn resort(children: &mut Vec<ScanNodeRef>, moved: &ScanNodeRef) {
    let Some(from) = children.iter().position(|child| child.ptr_eq(moved)) else { return };
    let moved = children.remove(from);
    let size = moved.borrow().size;
    let at = children.iter().position(|child| child.borrow().size < size).unwrap_or(children.len());
    children.insert(at, moved);
}

fn count_unreadable(node: &ScanNodeRef) -> i64 {
    let mut count = 0;
    let mut pending = vec![node.clone()];
    while let Some(node) = pending.pop() {
        let node = node.borrow();
        count += i64::from(node.unreadable);
        pending.extend(node.children.iter().flatten().cloned());
    }
    count
}

/// Drop `path` from the scan, subtracting it from every ancestor and the summary. False when the scan does not hold it (or it is the
/// volume root).
pub fn remove_from_scan(scan: &mut SavedScan, path: &str) -> bool {
    let Some(FoundNode { node, ancestors }) = find_node(scan, path) else { return false };
    let Some(parent) = ancestors.last() else { return false };
    if let Some(children) = &mut parent.borrow_mut().children {
        children.retain(|child| !child.ptr_eq(&node));
    }
    let (size, apparent, items) = {
        let node = node.borrow();
        (node.size, node.apparent, node.items)
    };
    for (index, ancestor) in ancestors.iter().enumerate().rev() {
        {
            let mut ancestor = ancestor.borrow_mut();
            ancestor.size = (ancestor.size - size).max(0);
            ancestor.apparent = (ancestor.apparent - apparent).max(0);
            ancestor.items = (ancestor.items - items).max(1);
        }
        if index > 0 && let Some(children) = &mut ancestors[index - 1].borrow_mut().children {
            resort(children, ancestor);
        }
    }
    let root = scan.root.borrow();
    let summary = &mut scan.summary;
    summary.scanned_bytes = root.size;
    summary.apparent_bytes = root.apparent;
    summary.items = root.items;
    summary.unreadable_dirs = (summary.unreadable_dirs - count_unreadable(&node)).max(0);
    // The space freed leaves "used" too, so what the scan could not see stays the same.
    summary.used_bytes_at_scan = summary.used_bytes_at_scan.map(|used| (used - size).max(0));
    true
}

/// `from` was renamed to `to` (same directory): rename its node (an entry it replaced is dropped first). A move to another directory is
/// not tracked and drops the node. False when the scan does not hold `from`.
pub fn rename_in_scan(scan: &mut SavedScan, from: &str, to: &str) -> bool {
    let Some(found) = find_node(scan, from).filter(|found| !found.ancestors.is_empty()) else { return false };
    // The directory, and the name in it.
    let split = |path: &str| {
        let slash = path.rfind('/');
        let parent = slash.filter(|at| *at > 0).map_or("/", |at| &path[..at]).to_owned();
        (parent, path[slash.map_or(0, |at| at + 1)..].to_owned())
    };
    let ((to_parent, new_name), (from_parent, _)) = (split(to), split(from));
    if to_parent != from_parent || new_name.is_empty() {
        return remove_from_scan(scan, from);
    }
    if find_node(scan, to).is_some() {
        remove_from_scan(scan, to);
    }
    found.node.borrow_mut().name = new_name;
    true
}

#[cfg(test)]
#[path = "tree_test.rs"]
mod tree_test;
