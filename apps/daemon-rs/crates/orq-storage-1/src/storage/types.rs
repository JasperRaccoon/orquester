//! Port of apps/daemon/src/storage/types.ts
//!
//! Seams between the storage scan service (`scan_service`, `tree`, `routes`) and the storage action guard / action routes (`guard`,
//! `action_routes`). The daemon's index wires one to the other; neither side imports the other's modules.
use async_trait::async_trait;
use orq_api_5::api_pkg::{StorageNodeActions, StorageNodeKind, StorageNodeProject};
use rt::{LocalBoxFuture, Result};
use std::rc::Rc;

/// What the tree query needs from the guard to annotate the nodes it returns.
pub trait StorageGuardPort {
    /// Action availability for a scanned `dir` or `file` node (`kind` is one of those two). Pure path logic on the scanned (already
    /// canonical: gdu does not follow symlinks) path: no I/O, so annotating hundreds of nodes per response is cheap. The action routes
    /// re-check every request against the real filesystem.
    fn actions_for(&self, path: &str, kind: StorageNodeKind) -> StorageNodeActions;
    /// The project a path is inside, if any (for the UI's "Open in Files").
    fn project_for(&self, path: &str) -> Option<StorageNodeProject>;
}

/// Tells whether a path is still on disk: [`StorageTreeMutations::apply_partial_delete`]'s callback.
pub type PathExists = Rc<dyn Fn(&str) -> LocalBoxFuture<'static, bool>>;

/// What the action routes need from the scan service to keep saved scans in step.
#[async_trait(?Send)]
pub trait StorageTreeMutations {
    /// The size the saved scan recorded for `path` (0 when it isn't in any saved scan). Read BEFORE deleting so the response can report
    /// it.
    fn size_of(&self, path: &str) -> i64;
    /// `path` was deleted: drop it from every saved scan that contains it, subtract its size from each ancestor, persist, and publish
    /// storage.changed. A path not in any scan is a no-op.
    async fn apply_delete(&self, path: &str) -> Result<()>;
    /// A delete of `path` stopped partway (a recursive rm removes what it can around an entry it may not touch): drop from every saved
    /// scan each entry at or under `path` that `exists` says is gone, persist, and publish storage.changed. Resolves to the bytes the
    /// saved scan recorded for the gone entries.
    async fn apply_partial_delete(&self, path: &str, exists: PathExists) -> Result<i64>;
    /// `from` was renamed to `to` (same parent): rename the node and every path under it, persist, publish.
    async fn apply_rename(&self, from: &str, to: &str) -> Result<()>;
}
