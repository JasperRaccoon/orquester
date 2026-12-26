//! Port of apps/daemon/src/boxes/remote/exec/git.ts
//!
//! GitService's route into a box: for a project that lives in a box, `git` runs THERE through `orq-agent`, with the same argv,
//! timeouts, buffer caps, per-repo serialization (GitService keys it by the project path, which the box shares) and output parsing as
//! on the host. The git panel's 2 s status polling (`GitWatcher`) calls `GitService::status`, so it runs in the box too. Workflow git
//! triggers are unaffected: they `ls-remote` the remote URL from the host.
//!
//! Env: never the host's. git gets the box user's HOME (so the box's own `~/.gitconfig`, with the workspace identity, HTTPS → SSH
//! rewrites and pinned host keys the box setup writes, applies). Remote access is SSH only, signed by the host's restricted ssh-agent
//! channel (`git_auth.rs`); no key or token is ever in the box.
use orq_boxes_1::boxes::contracts::{BoxConnection, BoxRegistry};
use orq_root_3::git::{GitExecRoute, GitRouteResolver};
use std::cell::RefCell;
use std::rc::{Rc, Weak};

/// The route of a connection. TS keys a `WeakMap` by the connection. The route itself must hold the connection weakly, or the entry
/// would keep it alive.
struct CachedRoute {
    connection: Weak<dyn BoxConnection>,
    route: GitExecRoute,
}
thread_local! {
    static ROUTES: RefCell<Vec<CachedRoute>> = const { RefCell::new(Vec::new()) };
}

/// The git route of one connected box (cached per connection, by identity).
pub fn box_git_route(connection: &Rc<dyn BoxConnection>) -> GitExecRoute {
    todo!()
}

/// The resolver GitService takes as `route`: `None` for a host project (decided from the registry alone, so host repos pay nothing),
/// the box's route once it is connected, and the registry's `BOX_NOT_READY` (409) otherwise. `locate` and `require_connected` are used.
pub fn create_box_git_route_resolver(registry: Rc<dyn BoxRegistry>) -> GitRouteResolver {
    todo!()
}
