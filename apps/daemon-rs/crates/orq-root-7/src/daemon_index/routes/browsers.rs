//! Browser tabs, desktops and, on the remote app, the DevTools frontend's assets.
use crate::daemon_index::server::ServerContext;
use std::rc::Rc;

/// Declare the browser, desktop and DevTools asset routes.
pub(in crate::daemon_index) fn register(ctx: &Rc<ServerContext>) {
    let _ = ctx;
    todo!()
}
