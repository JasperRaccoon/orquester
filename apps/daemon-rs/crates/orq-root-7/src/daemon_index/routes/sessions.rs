//! Agent chats, sessions (`/api/sessions`), their uploads, output streams and, on the socket, the agents' hook events.
use crate::daemon_index::server::ServerContext;
use std::rc::Rc;

/// Declare the chat and session routes.
pub(in crate::daemon_index) fn register(ctx: &Rc<ServerContext>) {
    let _ = ctx;
    todo!()
}
