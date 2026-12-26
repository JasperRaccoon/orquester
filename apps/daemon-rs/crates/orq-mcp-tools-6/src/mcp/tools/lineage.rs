//! Port of apps/daemon/src/mcp/tools/lineage.ts
//!
//! Catalog family module `lineage` (`fork_session`, `merge_back_session`; unified MCP design 2026-10-15 §4 rows 15 and 16) for both
//! audiences. `merge_back_session` sends a FORK's result to its parent, and delivers or discards a queued delivery for its receiver or
//! sender. A chat's fork is marked `agent_created` (the fork route honours it only from the forked chat's own agent, §13 c) and inherits
//! workflow ownership through the service (§5.4). Merge-back is for forks only: a delegated or opened chat's final reply goes back by
//! itself (§8.5). `get_session_lineage` and `resolve_merge_back` are folded into `get_session` and `merge_back_session` (§11).
//!
//! Every call goes through the daemon's own routes (`agent_chat_routes` fork, merge_back, merge_back_item), so the GUI's checks and the
//! host's refusals apply unchanged.
use orq_mcp_catalog_1::mcp::catalog::contract::AnyOrquesterTool;
use std::rc::Rc;

/// The daemon's refusals of a launch's Agent Profile.
const PROFILE_REFUSALS: &[&str] = &["PROFILE_NOT_FOUND", "PROFILE_NOT_READY", "PROFILE_UNSUPPORTED_AGENT"];

rt::string_enum! {
    /// merge_back_session's `action` on a queued delivery.
    enum MergeAction { Deliver = "deliver", Discard = "discard" }
}

fn build_fork_session() -> AnyOrquesterTool {
    todo!()
}

fn build_merge_back_session() -> AnyOrquesterTool {
    todo!()
}

thread_local! {
    static FORK_SESSION: AnyOrquesterTool = build_fork_session();
    static MERGE_BACK_SESSION: AnyOrquesterTool = build_merge_back_session();
    static FAMILY: Rc<[AnyOrquesterTool]> = Rc::from([fork_session_tool(), merge_back_session_tool()]);
}

/// `fork_session`: every call returns the same tool, the one in [`lineage_family`].
pub fn fork_session_tool() -> AnyOrquesterTool {
    FORK_SESSION.with(Rc::clone)
}

/// `merge_back_session`: every call returns the same tool, the one in [`lineage_family`].
pub fn merge_back_session_tool() -> AnyOrquesterTool {
    MERGE_BACK_SESSION.with(Rc::clone)
}

/// This family in the catalog (`catalog/mod.rs`): every call returns the same tools.
pub fn lineage_family() -> Rc<[AnyOrquesterTool]> {
    FAMILY.with(Rc::clone)
}
