pub mod catalog;
pub mod devices;
#[cfg(test)]
mod direct_testing;
pub mod files;
pub mod git;
pub mod images;
pub mod machines;
pub mod notify;
pub mod requests;
pub mod secret_runs;
pub mod secrets;
pub mod tailnet;
pub mod todos;
pub mod usage;
pub mod visuals;
pub mod workflows;
pub mod workflows_guide;

use orq_api_5::api_pkg::{ApprovalPreviewFieldRow, ApprovalPreviewSection, ApprovalPreviewWarningLevel};
use orq_contracts_1::mcp::daemon_api_contract::{DaemonOutcome, DaemonRequestOptions};
use orq_mcp_1::mcp::errors::ToolError;
use orq_mcp_2::mcp::addressing::{ProjectRef, resolve_project};
use orq_mcp_catalog_1::mcp::catalog::contract::{ScopeClaim, ScopeContext, ScopeReads, ScopeSelf, ThreadCaller, ToolCaller};
use rt::json::{self, Map, Value};
use rt::path::basename;
use serde::{Serialize, de::DeserializeOwned};
use serde_json::json;

// Objects

/// `object[key] = value`.
fn set(object: &mut Map<String, Value>, key: &str, value: impl Serialize) {
    object.insert(key.to_owned(), json::to_value(&value));
}

/// `{ ...target, ...source }`.
fn spread(target: &mut Map<String, Value>, source: Map<String, Value>) {
    for (key, value) in source {
        target.insert(key, value);
    }
}

/// The object `json!({ … })` made.
fn object(value: Value) -> Map<String, Value> {
    match value {
        Value::Object(object) => object,
        _ => Map::new(),
    }
}

/// `{ ...value }` of something that serialises to an object.
fn object_of(value: &impl Serialize) -> Map<String, Value> {
    object(json::to_value(value))
}

/// Makes a body's list readable as `Vec<T>`, `T` a struct whose every field has a default. TS only casts the daemon's rows, so an odd
/// field costs itself and never the row, nor the list; an entry that is no object at all is dropped.
fn tolerate_rows<T: DeserializeOwned>(rows: Option<&mut Value>) {
    let Some(Value::Array(rows)) = rows else { return };
    rows.retain_mut(|row| {
        if json::from_ref::<T>(row).is_ok() {
            return true;
        }
        let Value::Object(fields) = row else { return false };
        fields.retain(|key, value| json::from_value::<T>(json!({ (key.as_str()): value })).is_ok());
        true
    });
}

// Errors and daemon calls

fn tool_error(code: &str, message: impl Into<String>) -> rt::Error {
    ToolError::new(code, message).into()
}

/// The value of a daemon answer, or its refusal as a `ToolError`.
fn unwrap<T>(outcome: DaemonOutcome<T>) -> rt::Result<T> {
    outcome.map_err(|refusal| tool_error(&refusal.code, refusal.message))
}

/// `{ query: { … } }`.
fn with_query<const N: usize>(query: [(&str, &str); N]) -> DaemonRequestOptions {
    let query = query.into_iter().map(|(key, value)| (key.to_owned(), value.to_owned())).collect();
    DaemonRequestOptions { query: Some(query), ..Default::default() }
}

/// `{ body }`.
fn with_body(body: Value) -> DaemonRequestOptions {
    DaemonRequestOptions { body: Some(body), ..Default::default() }
}

/// The project a call reads: the named one, else the chat caller's own (by the plain `<workspaces_dir>/<ws>/<name>` the GUI records
/// under: the caller's own path is canonical); an external caller must name one.
async fn named_or_own_project(project: Option<&str>, ctx: &ScopeContext) -> rt::Result<ProjectRef> {
    if let Some(project) = project {
        return resolve_project(&*ctx.api, project, ctx.caller.thread()).await;
    }
    let Some(caller) = ctx.caller.thread() else {
        return Err(tool_error("INVALID_ARGUMENT", "project is required: an absolute path or \"<workspace>/<project>\"."));
    };
    if caller.project_path.is_empty() {
        return Err(tool_error("PROJECT_NOT_FOUND", "This chat has no project: pass project (list_projects)."));
    }
    resolve_project(&*ctx.api, &format!("{}/{}", caller.workspace, basename(&caller.project_path)), None).await
}

/// The calling chat of a chat tool: the executor never serves one to an external caller (defence in depth).
fn chat_caller<'c>(caller: &'c ToolCaller, tool: &str) -> rt::Result<&'c ThreadCaller> {
    caller.thread().ok_or_else(|| tool_error("TOOL_NOT_FOUND", format!("{tool} is a chat tool.")))
}

/// What a tool working on the calling chat alone claims: that chat, itself allowed.
fn own_chat_claim(ctx: &ScopeContext, reads: ScopeReads, writes: bool) -> ScopeClaim {
    let sessions = ctx.caller.thread().map(|caller| caller.thread_id.clone()).into_iter().collect();
    ScopeClaim { sessions, self_: Some(ScopeSelf::Allow), reads, writes, ..Default::default() }
}

// Sections, as this crate's cards write them

fn row(label: impl Into<String>, value: impl Into<String>) -> ApprovalPreviewFieldRow {
    ApprovalPreviewFieldRow { label: label.into(), value: value.into(), state: None }
}

fn fields(title: impl Into<String>, rows: Vec<ApprovalPreviewFieldRow>) -> ApprovalPreviewSection {
    ApprovalPreviewSection::Fields { title: Some(title.into()), rows }
}

fn titled_text(title: impl Into<String>, text: impl Into<String>) -> ApprovalPreviewSection {
    ApprovalPreviewSection::Text { title: Some(title.into()), text: text.into(), partial: None }
}

fn caution(text: impl Into<String>) -> ApprovalPreviewSection {
    ApprovalPreviewSection::Warning { level: ApprovalPreviewWarningLevel::Caution, text: text.into() }
}

#[cfg(test)]
#[path = "odd_rows_test.rs"]
mod odd_rows_test;
