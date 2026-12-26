//! /health, /api/info, the daemon, client, app and remotes configs, and the local shutdown route.
use crate::daemon_index::server::ServerContext;
use std::rc::Rc;

/// Declare the health, info, config and shutdown routes.
pub(in crate::daemon_index) fn register(ctx: &Rc<ServerContext>) {
    let _ = ctx;
    todo!()
}
