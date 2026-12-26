//! Port of apps/daemon/src/mcp/tools/git.ts
//!
//! Catalog family module `git` (get_git_state) (unified MCP design 2026-10-15 §4 row 21, §4.1, D-18): read-only views
//! over the daemon's git routes, capped like get_turn_diff. No git write tools.
use orq_mcp_catalog_1::mcp::catalog::contract::AnyOrquesterTool;
use std::rc::Rc;

/// Rows a list view keeps before it says `truncated` (each a short record).
const MAX_GIT_FILES: usize = 300;
const MAX_GIT_BRANCHES: usize = 200;
const MAX_GIT_UNTRACKED: usize = 200;
/// A commit body's most characters in `log`.
const MAX_COMMIT_BODY_CHARS: i64 = 1_000;
const DEFAULT_GIT_LOG: i64 = 20;
const MAX_GIT_LOG: i64 = 100;

rt::string_enum! {
    /// get_git_state's `view`.
    enum GitView { Status = "status", Branches = "branches", Log = "log", Diff = "diff" }
}

fn get_git_state() -> AnyOrquesterTool {
    todo!()
}

thread_local! {
    static FAMILY: Rc<[AnyOrquesterTool]> = Rc::from([get_git_state()]);
}

/// This family in the catalog (`catalog/mod.rs`): every call returns the same tools.
pub fn git_family() -> Rc<[AnyOrquesterTool]> {
    FAMILY.with(Rc::clone)
}
