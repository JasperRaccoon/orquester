//! Port of apps/daemon/src/mcp/todo-tools.ts
//!
//! The todo tools' access to the shared todo lists (unified MCP design 2026-10-15 D-19): every read and write goes through the
//! daemon's own `/api/todos` routes over [`DaemonApi`], so the lists an agent changes are the GUI's by construction (the `todos`
//! bus channel included).
//!
//! A list is addressed by its scope, a workspace (by name) or a project, and its id; a write first finds the id among that
//! scope's lists, so the scope a tool claims to the gate is the list's own. Every refusal is a `ToolError`.
use super::errors::ToolError;
use super::result::{MAX_ECHO_CHARS, clip_text};
use orq_api_5::api_pkg::{
    CreateTodoRequest, TodoItemRef, TodoScope, ToggleTodoItemRequest, UpdateTodoRequest, todo_toggle_route,
};
use orq_config_3::config_pkg::is_valid_name;
use orq_contracts_1::mcp::daemon_api_contract::{DaemonApi, DaemonMethod, DaemonRequestOptions, DaemonResponse};
use rt::uri::encode_uri_component;
use rt::{fs, json, path, str16};
use serde::{Deserialize, Serialize};
use serde_json::Value;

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

async fn is_directory(path: &str) -> bool {
    fs::stat(path).await.is_ok_and(|stats| stats.is_directory())
}

/// `record.<key>` of an answer TS only casts to its type: a missing or odd field is no error (`None`), a `null` answer is.
fn field<'a>(record: &'a Value, key: &str) -> rt::Result<Option<&'a Value>> {
    if record.is_null() {
        return Err(rt::Error::type_error(format!("Cannot read properties of null (reading '{key}')")));
    }
    Ok(record.get(key))
}

/// [`field`] as a text; empty when it is none.
fn text(record: &Value, key: &str) -> rt::Result<String> {
    Ok(field(record, key)?.and_then(Value::as_str).unwrap_or_default().into())
}

/// `record`: a `TodoListRecord`, as the routes answer it.
fn project_todo(record: &Value) -> rt::Result<TodoProjection> {
    Ok(TodoProjection {
        id: text(record, "id")?,
        name: text(record, "name")?,
        scope: TodoScope::from_name(&text(record, "scope")?).unwrap_or_default(),
        body: text(record, "body")?,
        created_at: text(record, "createdAt")?,
        updated_at: text(record, "updatedAt")?,
    })
}

/// A caller's value as a refusal quotes it: capped, quoted and escaped onto one line.
fn quoted(text: &str) -> String {
    json::quote(&clip_text(text, MAX_ECHO_CHARS))
}

/// The 404 for a list a scope does not have, said where the id is known: the id, quoted, and where the ids are.
fn missing_list(id: &str) -> ToolError {
    ToolError::new("NOT_FOUND", format!("No todo list with id {} there; list_todos shows the ids.", quoted(id)))
}

/// A failed `/api/todos` request as a [`ToolError`]. The routes answer `{code: "TODO_ERROR", message}` with the store's status:
/// 404 is the list named by `id` (reworded to name it), 409 CONFLICT, any other 4xx INVALID_ARGUMENT with the store's (safe)
/// text: the codes the in-process store's refusals always mapped to. A 5xx is never echoed (`daemon_error`).
fn todo_error(res: &DaemonResponse, id: Option<&str>) -> ToolError {
    let status = res.status;
    if let (404, Some(id)) = (status, id) {
        return missing_list(id);
    }
    if status >= 500 {
        return ToolError::new("INTERNAL", "The daemon failed handling the todo request.");
    }
    let message = match res.body.get("message").and_then(Value::as_str) {
        Some(message) if !str16::trim(message).is_empty() => message.to_string(),
        _ => format!("The daemon answered {status}."),
    };
    let code = match status {
        404 => "NOT_FOUND",
        409 => "CONFLICT",
        _ => "INVALID_ARGUMENT",
    };
    ToolError::new(code, message)
}

/// The wire address of a selector's lists: a workspace by name, or a project by its path, the key the GUI uses. Both must exist
/// under the workspaces root (`PROJECT_NOT_FOUND` otherwise). Uses only [`DaemonApi::workspaces_dir`].
pub async fn todo_list_ref(api: &dyn DaemonApi, sel: &TodoSelector) -> rt::Result<TodoListRef> {
    let not_found = |message: String| Err(ToolError::new("PROJECT_NOT_FOUND", message).into());
    if !is_valid_name(&sel.workspace) {
        return not_found("Invalid workspace name.".into());
    }
    if sel.project.as_deref().is_some_and(|project| !is_valid_name(project)) {
        return not_found("Invalid workspace/project name.".into());
    }
    let workspace_path = path::join(&[&api.workspaces_dir(), &sel.workspace]);
    if !is_directory(&workspace_path).await {
        return not_found(format!("No workspace \"{}\".", sel.workspace));
    }
    let Some(project) = &sel.project else {
        return Ok(TodoListRef { scope: TodoScope::Workspace, ref_key: sel.workspace.clone() });
    };
    let project_path = path::join(&[&workspace_path, project]);
    if !is_directory(&project_path).await {
        return not_found(format!("No project \"{project}\" in \"{}\".", sel.workspace));
    }
    Ok(TodoListRef { scope: TodoScope::Project, ref_key: project_path })
}

async fn list_records(api: &dyn DaemonApi, list_ref: TodoListRef) -> rt::Result<Vec<Value>> {
    let query = [("scope".to_string(), list_ref.scope.as_str().to_string()), ("refKey".to_string(), list_ref.ref_key)];
    let opts = DaemonRequestOptions { query: Some(query.into()), ..DaemonRequestOptions::default() };
    let res = api.request(DaemonMethod::Get, "/api/todos", opts).await?;
    if res.status >= 400 {
        return Err(todo_error(&res, None).into());
    }
    Ok(if let Value::Array(records) = res.body { records } else { Vec::new() })
}

/// The list `id` is among the selector's lists (`NOT_FOUND` when that scope has none by that id).
async fn find_record(api: &dyn DaemonApi, sel: &TodoSelector, id: &str) -> rt::Result<()> {
    for todo in &list_records(api, todo_list_ref(api, sel).await?).await? {
        if field(todo, "id")?.and_then(Value::as_str) == Some(id) {
            return Ok(());
        }
    }
    Err(missing_list(id).into())
}

fn with_body<T: Serialize>(body: &T) -> DaemonRequestOptions {
    DaemonRequestOptions { body: Some(json::to_value(body)), ..DaemonRequestOptions::default() }
}

async fn put_record(api: &dyn DaemonApi, id: &str, patch: UpdateTodoRequest) -> rt::Result<Value> {
    let res = api.request(DaemonMethod::Put, &format!("/api/todos/{}", encode_uri_component(id)), with_body(&patch)).await?;
    if res.status >= 400 {
        return Err(todo_error(&res, Some(id)).into());
    }
    Ok(res.body)
}

/// The selector's lists, oldest first (the store's order).
pub async fn list_todo_lists(api: &dyn DaemonApi, sel: &TodoSelector) -> rt::Result<Vec<TodoProjection>> {
    list_records(api, todo_list_ref(api, sel).await?).await?.iter().map(project_todo).collect()
}

/// Create an empty list called `name` in the selector's scope.
pub async fn create_todo_list(api: &dyn DaemonApi, sel: &TodoSelector, name: &str) -> rt::Result<TodoProjection> {
    let list_ref = todo_list_ref(api, sel).await?;
    let body = CreateTodoRequest { scope: list_ref.scope, ref_key: list_ref.ref_key, name: Some(name.into()) };
    let res = api.request(DaemonMethod::Post, "/api/todos", with_body(&body)).await?;
    if res.status >= 400 {
        return Err(todo_error(&res, None).into());
    }
    project_todo(&res.body)
}

/// Rename and/or replace the whole body of the selector's list `id`.
pub async fn update_todo_list(api: &dyn DaemonApi, sel: &TodoSelector, id: &str, patch: UpdateTodoRequest) -> rt::Result<TodoProjection> {
    find_record(api, sel, id).await?;
    project_todo(&put_record(api, id, patch).await?)
}

/// Delete the selector's list `id`.
pub async fn delete_todo_list(api: &dyn DaemonApi, sel: &TodoSelector, id: &str) -> rt::Result<TodoDeleteResult> {
    find_record(api, sel, id).await?;
    let path = format!("/api/todos/{}", encode_uri_component(id));
    let res = api.request(DaemonMethod::Delete, &path, DaemonRequestOptions::default()).await?;
    if res.status >= 400 {
        return Err(todo_error(&res, Some(id)).into());
    }
    Ok(TodoDeleteResult { deleted: true })
}

/// Check or uncheck one item of the selector's list `id`, by its 1-based index among the list's items or by its exact text
/// (trimmed, case-insensitive), through the daemon's ATOMIC toggle route (`todo_toggle_route`): the daemon edits that item's
/// mark in the stored body in one step, so an edit made meanwhile, by the user or another agent, is never overwritten. An
/// explicit `checked` equal to the item's state writes nothing; `None` flips it.
pub async fn toggle_todo_item(api: &dyn DaemonApi, sel: &TodoSelector, id: &str, item: TodoItemRef, checked: Option<bool>) -> rt::Result<TodoToggleResult> {
    find_record(api, sel, id).await?;
    let body = ToggleTodoItemRequest { item, checked };
    let res = api.request(DaemonMethod::Post, &todo_toggle_route(id), with_body(&body)).await?;
    if res.status >= 400 {
        return Err(todo_error(&res, Some(id)).into());
    }
    let answer = &res.body;
    Ok(TodoToggleResult {
        id: text(answer, "id")?,
        item: text(answer, "item")?,
        checked: field(answer, "checked")?.and_then(Value::as_bool).unwrap_or_default(),
        body: text(answer, "body")?,
    })
}

#[cfg(test)]
#[path = "todo_tools_test.rs"]
mod todo_tools_test;
