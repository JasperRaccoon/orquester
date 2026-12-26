//! Port of apps/daemon/src/mcp/tools/notify.ts
//!
//! Catalog family module `notify` (notify_user) (unified MCP design 2026-10-15 §4 row 19, §4.1, §5.6).
use orq_mcp_catalog_1::mcp::catalog::contract::AnyOrquesterTool;
use std::rc::Rc;

fn notify_user() -> AnyOrquesterTool {
    todo!()
}

thread_local! {
    static FAMILY: Rc<[AnyOrquesterTool]> = Rc::from([notify_user()]);
}

/// This family in the catalog (`catalog/mod.rs`): every call returns the same tools.
pub fn notify_family() -> Rc<[AnyOrquesterTool]> {
    FAMILY.with(Rc::clone)
}
