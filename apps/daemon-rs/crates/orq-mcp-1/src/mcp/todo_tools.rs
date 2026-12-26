//! Port of apps/daemon/src/mcp/todo-tools.ts
//!
//! The todo tools' access to the shared todo lists (unified MCP design 2026-10-15 D-19): every read and write goes through the
//! daemon's own `/api/todos` routes over [`DaemonApi`], so the lists an agent changes are the GUI's by construction (the `todos`
//! bus channel included).
//!
//! A list is addressed by its scope, a workspace (by name) or a project, and its id; a write first finds the id among that
//! scope's lists, so the scope a tool claims to the gate is the list's own. Every refusal is a `ToolError`.
use orq_api_5::api_pkg::{TodoItemRef, TodoScope, UpdateTodoRequest};
use orq_contracts_1::mcp::daemon_api_contract::DaemonApi;
use serde::{Deserialize, Serialize};

/// A list as the tools show it: the record without its `refKey`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TodoProjection {
    pub id: String,
    pub name: String,
    pub scope: TodoScope,
    pub body: String,
    pub created_at: String,
    pub updated_at: String,
}

/// Whose lists: a workspace's, or with `project` that project's.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TodoSelector {
    pub workspace: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
}

/// The item as matched, its state now, the list's whole body now.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TodoToggleResult {
    pub id: String,
    pub item: String,
    pub checked: bool,
    pub body: String,
}

/// [`delete_todo_list`]'s answer: `{deleted: true}`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TodoDeleteResult {
    pub deleted: bool,
}

/// Where a list lives on the wire: `scope` + `refKey` (the workspace name, or the project path).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TodoListRef {
    pub scope: TodoScope,
    pub ref_key: String,
}

/// The wire address of a selector's lists: a workspace by name, or a project by its path, the key the GUI uses. Both must exist
/// under the workspaces root (`PROJECT_NOT_FOUND` otherwise). Uses only [`DaemonApi::workspaces_dir`].
pub async fn todo_list_ref(api: &dyn DaemonApi, sel: &TodoSelector) -> rt::Result<TodoListRef> {
    todo!()
}

/// The selector's lists, oldest first (the store's order).
pub async fn list_todo_lists(api: &dyn DaemonApi, sel: &TodoSelector) -> rt::Result<Vec<TodoProjection>> {
    todo!()
}

/// Create an empty list called `name` in the selector's scope.
pub async fn create_todo_list(api: &dyn DaemonApi, sel: &TodoSelector, name: &str) -> rt::Result<TodoProjection> {
    todo!()
}

/// Rename and/or replace the whole body of the selector's list `id`.
pub async fn update_todo_list(api: &dyn DaemonApi, sel: &TodoSelector, id: &str, patch: UpdateTodoRequest) -> rt::Result<TodoProjection> {
    todo!()
}

/// Delete the selector's list `id`.
pub async fn delete_todo_list(api: &dyn DaemonApi, sel: &TodoSelector, id: &str) -> rt::Result<TodoDeleteResult> {
    todo!()
}

/// Check or uncheck one item of the selector's list `id`, by its 1-based index among the list's items or by its exact text
/// (trimmed, case-insensitive), through the daemon's ATOMIC toggle route (`todo_toggle_route`): the daemon edits that item's
/// mark in the stored body in one step, so an edit made meanwhile, by the user or another agent, is never overwritten. An
/// explicit `checked` equal to the item's state writes nothing; `None` flips it.
pub async fn toggle_todo_item(api: &dyn DaemonApi, sel: &TodoSelector, id: &str, item: TodoItemRef, checked: Option<bool>) -> rt::Result<TodoToggleResult> {
    todo!()
}
