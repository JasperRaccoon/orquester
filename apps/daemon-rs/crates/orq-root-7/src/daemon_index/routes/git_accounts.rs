//! Connected git accounts (`/api/accounts`).
use crate::daemon_index::server::ServerContext;
use std::rc::Rc;

/// Declare the git account routes.
pub(in crate::daemon_index) fn register(ctx: &Rc<ServerContext>) {
    let _ = ctx;
    todo!()
}
