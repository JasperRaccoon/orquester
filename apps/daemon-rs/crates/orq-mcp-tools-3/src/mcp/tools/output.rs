//! Port of apps/daemon/src/mcp/tools/output.ts
//!
//! Catalog family module `output` (Tool output: `read_tool_output`; unified MCP design 2026-10-15 §4 row 7): a content read,
//! `chat-extras` for chat callers.
use orq_mcp_catalog_1::mcp::catalog::contract::AnyOrquesterTool;
use std::rc::Rc;

/// A window's default size, in UTF-8 bytes of the text.
const DEFAULT_OUTPUT_BYTES: i64 = 40_000;
/// The largest window one call takes: 5 000 under `ok()`'s 60 000-byte cap (`result.rs`), as read_transcript's `maxChars` is.
const MAX_OUTPUT_BYTES: i64 = 55_000;

fn read_tool_output() -> AnyOrquesterTool {
    todo!()
}

thread_local! {
    static FAMILY: Rc<[AnyOrquesterTool]> = Rc::from([read_tool_output()]);
}

/// This family in the catalog (`catalog/mod.rs`): every call returns the same tools.
pub fn output_family() -> Rc<[AnyOrquesterTool]> {
    FAMILY.with(Rc::clone)
}
