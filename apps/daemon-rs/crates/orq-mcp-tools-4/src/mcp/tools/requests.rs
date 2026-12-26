//! Port of apps/daemon/src/mcp/tools/requests.ts
//!
//! Catalog family module `requests` (Provider requests: respond_to_request) (unified MCP design
//! 2026-10-15 §4 row 17, §4.1, D-21). It answers PROVIDER requests only — the questions and tool approvals in the thread snapshot.
//! Orquester cards (tool approvals, boundary and secret cards, an older build's toolset cards) have their own ids, are never in
//! that snapshot, and are answered only on their card route (§7.3, §12.1): an id of one is not found here.
use orq_api_agent_chat_13::api_pkg::agent_chat::ApprovalDecision;
use orq_mcp_catalog_1::mcp::catalog::contract::AnyOrquesterTool;
use std::rc::Rc;

/// The decisions respond_to_request takes, in its schema's order.
const DECISIONS: &[ApprovalDecision] = &[
    ApprovalDecision::Accept,
    ApprovalDecision::AcceptForSession,
    ApprovalDecision::AcceptAlways,
    ApprovalDecision::Decline,
    ApprovalDecision::Cancel,
];

/// How many of the caller's values one refusal quotes; the rest are counted.
const MAX_QUOTED_VALUES: usize = 5;

const OWN_CHILDREN_RESPOND: &str = "respond_to_request answers only the questions of chats this chat created (create_session, fork_session); the user answers the rest.";

fn respond_to_request() -> AnyOrquesterTool {
    todo!()
}

thread_local! {
    static FAMILY: Rc<[AnyOrquesterTool]> = Rc::from([respond_to_request()]);
}

/// This family in the catalog (`catalog/mod.rs`): every call returns the same tools.
pub fn requests_family() -> Rc<[AnyOrquesterTool]> {
    FAMILY.with(Rc::clone)
}
