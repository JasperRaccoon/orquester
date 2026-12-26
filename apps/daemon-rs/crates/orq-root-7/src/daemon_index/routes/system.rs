//! Host status and storage, agents' past conversations, the registry and templates, usage, and `/api/open`.
use crate::daemon_index::server::ServerContext;
use std::rc::Rc;

/// Declare the system, storage, registry, template and usage routes.
pub(in crate::daemon_index) fn register(ctx: &Rc<ServerContext>) {
    let _ = ctx;
    todo!()
}
