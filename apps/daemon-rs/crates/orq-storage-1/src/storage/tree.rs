//! Port of apps/daemon/src/storage/tree.ts
use super::types::StorageGuardPort;
use orq_api_5::api_pkg::{StorageScanSummary, StorageTreeResponse};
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
    todo!()
}

/// Path segments of `path` below `volume`, or `None` when it is not inside it.
pub fn segments_below(volume: &str, path: &str) -> Option<Vec<String>> {
    todo!()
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
    todo!()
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
    todo!()
}

/// Drop `path` from the scan, subtracting it from every ancestor and the summary. False when the scan does not hold it (or it is the
/// volume root).
pub fn remove_from_scan(scan: &mut SavedScan, path: &str) -> bool {
    todo!()
}

/// `from` was renamed to `to` (same directory): rename its node (an entry it replaced is dropped first). A move to another directory is
/// not tracked and drops the node. False when the scan does not hold `from`.
pub fn rename_in_scan(scan: &mut SavedScan, from: &str, to: &str) -> bool {
    todo!()
}
