//! Workspaces and projects (`/api/workspaces`) and the recent projects.
use crate::daemon_index::server::ServerContext;
use std::rc::Rc;

/// Declare the workspace, project and recent-project routes.
pub(in crate::daemon_index) fn register(ctx: &Rc<ServerContext>) {
    let _ = ctx;
    todo!()
}
