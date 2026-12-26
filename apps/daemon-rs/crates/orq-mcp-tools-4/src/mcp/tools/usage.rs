//! Port of apps/daemon/src/mcp/tools/usage.ts
//!
//! Catalog family module `usage` (get_usage) (unified MCP design 2026-10-15 §4 row 18, §4.1, ruling S9): quota
//! windows, cost by day or ISO week, and one chat session's tokens and cost.
use orq_mcp_catalog_1::mcp::catalog::contract::AnyOrquesterTool;
use std::rc::Rc;

rt::string_enum! {
    /// get_usage's `include`.
    enum Include { Quota = "quota", Cost = "cost", Session = "session" }
}

/// The agents whose cost comes from Orquester's own chat logs (`/api/usage/chat-threads`).
const CHAT_AGENTS: &[&str] = &["grok", "opencode"];

fn get_usage() -> AnyOrquesterTool {
    todo!()
}

thread_local! {
    static FAMILY: Rc<[AnyOrquesterTool]> = Rc::from([get_usage()]);
}

/// This family in the catalog (`catalog/mod.rs`): every call returns the same tools.
pub fn usage_family() -> Rc<[AnyOrquesterTool]> {
    FAMILY.with(Rc::clone)
}
