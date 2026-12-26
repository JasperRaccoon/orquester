//! The event stream (`/events`), the WebSockets, the agent host's socket-only routes and, on the remote app, /mcp.
use crate::daemon_index::server::ServerContext;
use std::rc::Rc;

/// Declare the event stream, the WebSocket routes, the session-tool routes and /mcp.
pub(in crate::daemon_index) fn register(ctx: &Rc<ServerContext>) {
    let _ = ctx;
    todo!()
}
