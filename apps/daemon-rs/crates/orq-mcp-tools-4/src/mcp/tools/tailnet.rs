//! Port of apps/daemon/src/mcp/tools/tailnet.ts
//!
//! Catalog family `tailnet` (tailnet machines spec 2026-11-22 §4.7.4): `share_preview` and `unshare_preview`, chat-only, advertised
//! while Tailscale on the daemon host can serve HTTPS (`session_tools/manifest.rs`). Act tier, no card: a share reaches only
//! tailnet members, and the daemon ends it when the chat closes or the port stops listening.
//!
//! Both go through `DaemonApi::request` to `tailnet_routes::previews`, whose handler reads the chat and its project from the stamped
//! agent principal (a box project's port is shared through its host forward) and never takes a port another app serves.
use orq_mcp_catalog_1::mcp::catalog::contract::AnyOrquesterTool;
use std::rc::Rc;

fn share_preview() -> AnyOrquesterTool {
    todo!()
}

fn unshare_preview() -> AnyOrquesterTool {
    todo!()
}

thread_local! {
    static FAMILY: Rc<[AnyOrquesterTool]> = Rc::from([share_preview(), unshare_preview()]);
}

/// This family in the catalog (`catalog/mod.rs`): every call returns the same tools.
pub fn tailnet_family() -> Rc<[AnyOrquesterTool]> {
    FAMILY.with(Rc::clone)
}
