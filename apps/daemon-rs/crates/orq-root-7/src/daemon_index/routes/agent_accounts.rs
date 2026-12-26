//! Managed agent accounts and their sign-in links (`/api/agent-accounts`).
use crate::daemon_index::server::ServerContext;
use std::rc::Rc;

/// Declare the agent account routes.
pub(in crate::daemon_index) fn register(ctx: &Rc<ServerContext>) {
    let _ = ctx;
    todo!()
}
