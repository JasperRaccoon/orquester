//! Port of apps/daemon/src/storage/action-routes.ts
//!
//! The Storage view's guarded actions (design §4): delete, rename and download any scanned path on the host the service user may touch,
//! outside the /api/fs sandbox; a delete it lacks permission for is finished as root where the host gives it passwordless sudo. Every
//! request is re-judged by the guard against the real filesystem (a symlinked parent is judged where it points), then mirrors its /api/fs
//! sibling: DELETE /api/fs's side effects (closing what is rooted in the tree on every delete, the workspaces notice inside the workspaces
//! root), rename's no-overwrite rule, download's streaming and zip.
use super::guard::StorageGuard;
use super::types::StorageTreeMutations;
use fastify::Fastify;
use rt::{LocalBoxFuture, Result};
use std::rc::Rc;

/// What [`register_storage_action_routes`] needs.
#[derive(Clone)]
pub struct StorageActionRouteDeps {
    pub guard: Rc<dyn StorageGuard>,
    pub tree: Rc<dyn StorageTreeMutations>,
    /// `(canonical_path, raw_path)`: close the sessions, browser tabs and desktops rooted in a tree about to be deleted (DELETE /api/fs's).
    pub close_tree_users: Rc<dyn Fn(&str, &str) -> LocalBoxFuture<'static, Result<()>>>,
    /// A dir was created/renamed/deleted under this parent dir (a realpath): DELETE /api/fs's and rename's.
    pub notify_workspaces_changed: Rc<dyn Fn(&str) -> LocalBoxFuture<'static, Result<()>>>,
    /// False off Linux: every route answers 501.
    pub supported: bool,
    /// Finishes a delete the service user lacks permission for; `rm -rf` through `sudo -n` when `None`.
    pub remove_as_root: Option<Rc<dyn Fn(&str) -> LocalBoxFuture<'static, Result<RootRemoval>>>>,
}

/// How a removal as root went.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RootRemoval {
    /// TS `{ ok: true }`.
    Removed,
    /// The service user can't run the removal as root without a password.
    Unavailable,
    /// It ran and failed.
    Failed { message: String },
}

/// The delete, rename and download routes of the API's `storage_routes`.
pub fn register_storage_action_routes(app: &Fastify, deps: StorageActionRouteDeps) {
    todo!()
}
