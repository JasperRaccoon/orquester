//! Port of apps/daemon/src/mcp/tools/search.ts
//!
//! Catalog family module `search` (Search: `search_sessions`; unified MCP design 2026-10-15 §4 row 9, §5.1, §13 b): a content read.
//! A chat caller searches its own project by default; a named other project follows the §5.2 matrix (a card where required);
//! `project: "all"` is never carded: below Full access it is narrowed to the projects the caller may read without one (`auto`: its
//! workspace; below: its own project).
use orq_mcp_catalog_1::mcp::catalog::contract::AnyOrquesterTool;
use std::rc::Rc;

/// A hit's title, in code points: the longest title create_session and update_session accept, so a title set through the MCP is never
/// cut, only a longer one given in the GUI, which does not bound it.
const SEARCH_TITLE_CHARS: i64 = 300;
/// A hit's snippet, in code points. The host's is FTS5's 12-token excerpt (`agent_host/index/queries.rs`), far shorter in prose or
/// code; only a giant token or a long run of separators (whitespace, rules, box drawing) reaches the cap.
const SEARCH_SNIPPET_CHARS: i64 = 300;
/// The palette's own count per search (`CONVERSATION_SEARCH_LIMIT`).
const DEFAULT_LIMIT: i64 = 20;

/// `indexed: false`: the host could not load or open its thread index, or it is stopping or being replaced (an older host has no
/// search at all). A rebuilt index is not this case: it answers while it catches up, with what it has.
const UNAVAILABLE_HINT: &str = "Search is unavailable on this host right now: the agent host has no usable thread index (it could not load or open one, or it is restarting). Try again later; read_transcript still reads each session.";

fn search_sessions() -> AnyOrquesterTool {
    todo!()
}

thread_local! {
    static FAMILY: Rc<[AnyOrquesterTool]> = Rc::from([search_sessions()]);
}

/// This family in the catalog (`catalog/mod.rs`): every call returns the same tools.
pub fn search_family() -> Rc<[AnyOrquesterTool]> {
    FAMILY.with(Rc::clone)
}
