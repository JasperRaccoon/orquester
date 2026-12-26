//! Port of apps/daemon/src/boxes/remote/fs/routes.ts
//!
//! The `/api/fs/*` routes for paths inside a box project.
//!
//! [`register_box_fs_routing`] installs ONE `preHandler` hook on the daemon's app. For each file route it finds the request's target
//! path, asks the `BoxRegistry` where it lives, and:
//!
//! - host (no registry, the plugin off, a host project): does nothing; the route's own handler runs, unchanged;
//! - a box project: answers the request here, through the box link, with the same request validation, status codes, error codes and
//!   response shapes as the host handler, and the host handler never runs;
//! - a box that is not usable: 409 `BOX_NOT_READY` / 410 `BOX_DESTROYED`.
//!
//! Containment: the box project's folder is the sandbox root. Each target is realpath'd IN THE BOX (its deepest existing ancestor)
//! and must stay inside the project's folder (also realpath'd in the box); the folder itself must be inside the daemon's `fsRoot`
//! (checked on the host, where its stub is). Every path in and out is a host path; Windows boxes map both ways (`paths.rs`), error
//! messages included.
use fastify::Fastify;
use orq_boxes_1::boxes::contracts::BoxRegistry;
use rt::{LocalBoxFuture, Result};
use std::rc::Rc;

/// What the file routes of box projects use.
#[derive(Clone)]
pub struct BoxFsRoutingDeps {
    /// The registry, read per request (absent while the plugin is off: everything is host).
    pub boxes: Rc<dyn Fn() -> Option<Rc<dyn BoxRegistry>>>,
    /// The daemon's file sandbox root, read per request (it follows `PUT /api/config/daemon`).
    pub fs_root: Rc<dyn Fn() -> String>,
    /// `/api/fs/raw`'s in-memory cap (the host route's own).
    pub raw_max_bytes: i64,
    /// `(safe, raw)`: close the sessions, browser tabs and desktops rooted at a deleted tree, as `DELETE /api/fs` does on the host.
    /// `safe` is the checked path, `raw` the request's own (resolved) spelling.
    pub close_under: Rc<dyn Fn(String, String) -> LocalBoxFuture<'static, Result<()>>>,
}

/// `path` with its deepest existing ancestor realpath'd ON THIS HOST (what the host handlers would touch). The desktop routes refuse
/// a path that leads into a box project the same way.
pub async fn host_realpath(path: &str) -> String {
    todo!()
}

/// Route `/api/fs/*` requests for box-project paths to the box (see the module doc). Registered once per app; host paths fall through
/// to the host handlers.
///
/// A path is located as the host handler would resolve it (relative to the daemon's cwd). One that reads as a host path but resolves
/// on this host into a box project (a symlink to its folder, `..` through one) is refused: the host handler would act on the
/// project's empty stub, and the box handler only takes the project's own spelling.
pub fn register_box_fs_routing(app: &Fastify, deps: BoxFsRoutingDeps) {
    todo!()
}
