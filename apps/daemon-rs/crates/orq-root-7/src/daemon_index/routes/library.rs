//! The routes other modules own over the shared services (to-dos, saved prompts, identities, plugins, workflows, profiles, …) and Web Push.
use crate::daemon_index::server::ServerContext;
use std::rc::Rc;

/// Declare the to-do and push routes and mount every module's own.
pub(in crate::daemon_index) fn register(ctx: &Rc<ServerContext>) {
    let _ = ctx;
    todo!()
}
