//! The file browser (`/api/fs`), after the hook that sends a box project's paths to its box.
use crate::daemon_index::server::ServerContext;
use std::rc::Rc;

/// Declare the file routes.
pub(in crate::daemon_index) fn register(ctx: &Rc<ServerContext>) {
    let _ = ctx;
    todo!()
}
