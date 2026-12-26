//! Port of apps/daemon/src/mcp/tools/watch.ts
//!
//! Catalog family module `watch` (Waiting: `wait_for_session`; unified MCP design 2026-10-15 §4 row 14, §8.1, §13 a, §13 d) for both
//! audiences. Content rights, the scope claim, the chat result frame and the Attention Center order are `session_access.rs`'s.
use orq_mcp_catalog_1::mcp::catalog::contract::AnyOrquesterTool;
use std::rc::Rc;

const MAX_WAIT_SECONDS: i64 = 600;
const MAX_WAIT_SESSIONS: usize = 20;

fn build_wait_for_session() -> AnyOrquesterTool {
    todo!()
}

thread_local! {
    static WAIT_FOR_SESSION: AnyOrquesterTool = build_wait_for_session();
    static FAMILY: Rc<[AnyOrquesterTool]> = Rc::from([wait_for_session_tool()]);
}

/// `wait_for_session`: every call returns the same tool, the one in [`watch_family`].
pub fn wait_for_session_tool() -> AnyOrquesterTool {
    WAIT_FOR_SESSION.with(Rc::clone)
}

/// This family in the catalog (`catalog/mod.rs`): every call returns the same tools.
pub fn watch_family() -> Rc<[AnyOrquesterTool]> {
    FAMILY.with(Rc::clone)
}
