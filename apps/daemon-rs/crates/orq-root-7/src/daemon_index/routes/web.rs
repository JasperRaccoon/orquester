//! The static web client, its fallback build and the single-page fallback.
use crate::daemon_index::server::ServerContext;
use std::rc::Rc;

/// Serve the web build, when this app has one.
pub(in crate::daemon_index) fn register(ctx: &Rc<ServerContext>) {
    let _ = ctx;
    todo!()
}
