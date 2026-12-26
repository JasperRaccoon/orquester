//! Port of apps/daemon/src/mcp/tools/step-report.ts
//!
//! Catalog family module `step-report` (`report_step_result`): spec 2026-11-10 §5.2, §8.
//!
//! Chat audience only. Every chat sees it (there is no per-chat tool switch), but it succeeds only for the current session of a running
//! pass of an agent block that declared outcomes/outputs: the daemon finds that pass from the calling chat (the request's agent
//! principal), never from an argument. Act tier with nothing for the gate to classify, so it never opens a card: a workflow-owned chat
//! has no Admin tier at all.
use orq_mcp_catalog_1::mcp::catalog::contract::AnyOrquesterTool;
use std::rc::Rc;

/// What the agent reads back on success (§5.2): the tool does not end the turn itself.
pub const STEP_REPORT_RECORDED: &str = "Recorded. End your turn now.";

fn report_step_result() -> AnyOrquesterTool {
    todo!()
}

thread_local! {
    static FAMILY: Rc<[AnyOrquesterTool]> = Rc::from([report_step_result()]);
}

/// This family in the catalog (`catalog/mod.rs`): every call returns the same tools.
pub fn step_report_family() -> Rc<[AnyOrquesterTool]> {
    FAMILY.with(Rc::clone)
}
