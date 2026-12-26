//! Port of apps/daemon/src/mcp/tools/todos.ts
//!
//! Catalog family module `todos` (Notes: list_todos, update_todos) — unified MCP design 2026-10-15 §4 rows 22–23.
//! Both audiences; Read / Act in the `notes` toolset. Every read and write goes through `/api/todos` (`../todo_tools.rs`, D-19).
//!
//! Scope: a project's lists claim that project (the gate's matrix, §5.2). A workspace's own lists belong to no project: they claim
//! that workspace (`ScopeClaim::workspaces`). In the caller's own workspace they are the caller's; in another workspace the S13 rule
//! applies as for a project there — a read below Full access is a card, a write always a card — and never a grant.
use orq_mcp_catalog_1::mcp::catalog::contract::AnyOrquesterTool;
use std::rc::Rc;

const CHAT_DEFAULT_NOTE: &str = "Without workspace or project: this chat's project.";
/// The most of a list's name, or of a toggled item, a result keeps when even an empty body leaves it over one result.
const LAST_RESORT_TEXT_CHARS: i64 = 200;

rt::string_enum! {
    /// update_todos' `action`.
    enum UpdateAction { Create = "create", Update = "update", Toggle = "toggle", Delete = "delete" }
}

fn list_todos() -> AnyOrquesterTool {
    todo!()
}

fn update_todos() -> AnyOrquesterTool {
    todo!()
}

thread_local! {
    static FAMILY: Rc<[AnyOrquesterTool]> = Rc::from([list_todos(), update_todos()]);
}

/// This family in the catalog (`catalog/mod.rs`): every call returns the same tools.
pub fn todos_family() -> Rc<[AnyOrquesterTool]> {
    FAMILY.with(Rc::clone)
}
