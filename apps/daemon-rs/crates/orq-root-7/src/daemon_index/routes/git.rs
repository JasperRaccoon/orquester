//! A project's repo (`/api/git`).
use crate::daemon_index::server::ServerContext;
use std::rc::Rc;

/// Declare the git routes.
pub(in crate::daemon_index) fn register(ctx: &Rc<ServerContext>) {
    let _ = ctx;
    todo!()
}
