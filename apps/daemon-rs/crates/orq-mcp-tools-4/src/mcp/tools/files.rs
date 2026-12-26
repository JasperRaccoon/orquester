//! Port of apps/daemon/src/mcp/tools/files.ts
//!
//! Catalog family module `files` (read_file) (unified MCP design 2026-10-15 §4 row 20, §5.1 ruling S6, D-19): a file
//! (paged) or a directory listing, through `DaemonApi::read_file_range` / `list_directory`.
use orq_mcp_catalog_1::mcp::catalog::contract::AnyOrquesterTool;
use std::rc::Rc;

fn read_file() -> AnyOrquesterTool {
    todo!()
}

thread_local! {
    static FAMILY: Rc<[AnyOrquesterTool]> = Rc::from([read_file()]);
}

/// This family in the catalog (`catalog/mod.rs`): every call returns the same tools.
pub fn files_family() -> Rc<[AnyOrquesterTool]> {
    FAMILY.with(Rc::clone)
}
