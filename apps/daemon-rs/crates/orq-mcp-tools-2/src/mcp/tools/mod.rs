pub mod desktop_preview;
pub mod desktops;
pub mod saved_prompts;
pub mod secret_files;
pub mod step_report;
pub mod workflow_preview;

#[cfg(test)]
mod direct_testing;

use orq_api_5::api_pkg::{AgentRuntimeMode, ApprovalPreviewFieldRow, ApprovalPreviewFieldState, ApprovalPreviewSection, ApprovalPreviewWarningLevel};
use orq_mcp_catalog_1::mcp::catalog::contract::ThreadCaller;
use rt::json::{self, Map, Value};
use rt::path::basename;
use serde::Serialize;

/// `object[key] = value`.
fn set(object: &mut Map<String, Value>, key: &str, value: impl Serialize) {
    object.insert(key.to_owned(), json::to_value(&value));
}

fn is_full_access(caller: &ThreadCaller) -> bool {
    caller.runtime_mode == AgentRuntimeMode::FullAccess
}

/// The project argument a chat naming none means: its own as `ws/project`; `None` when it has none.
fn own_project_ref(caller: Option<&ThreadCaller>) -> Option<String> {
    let caller = caller.filter(|caller| !caller.project_path.is_empty() && !caller.workspace.is_empty())?;
    Some(format!("{}/{}", caller.workspace, basename(&caller.project_path)))
}

// Sections, as this crate's cards write them

fn row(label: impl Into<String>, value: impl Into<String>) -> ApprovalPreviewFieldRow {
    ApprovalPreviewFieldRow { label: label.into(), value: value.into(), state: None }
}

fn flagged_row(label: impl Into<String>, value: impl Into<String>) -> ApprovalPreviewFieldRow {
    ApprovalPreviewFieldRow { state: Some(ApprovalPreviewFieldState::Flagged), ..row(label, value) }
}

fn fields(title: impl Into<String>, rows: Vec<ApprovalPreviewFieldRow>) -> ApprovalPreviewSection {
    ApprovalPreviewSection::Fields { title: Some(title.into()), rows }
}

const fn untitled_fields(rows: Vec<ApprovalPreviewFieldRow>) -> ApprovalPreviewSection {
    ApprovalPreviewSection::Fields { title: None, rows }
}

fn text(text: impl Into<String>) -> ApprovalPreviewSection {
    ApprovalPreviewSection::Text { title: None, text: text.into(), partial: None }
}

fn titled_text(title: impl Into<String>, text: impl Into<String>) -> ApprovalPreviewSection {
    ApprovalPreviewSection::Text { title: Some(title.into()), text: text.into(), partial: None }
}

fn code(title: impl Into<String>, language: &str, text: impl Into<String>) -> ApprovalPreviewSection {
    ApprovalPreviewSection::Code { title: title.into(), language: Some(language.to_owned()), text: text.into(), partial: None, sha256: None }
}

/// A code section that names no language.
fn plain_code(title: impl Into<String>, text: impl Into<String>) -> ApprovalPreviewSection {
    ApprovalPreviewSection::Code { title: title.into(), language: None, text: text.into(), partial: None, sha256: None }
}

fn diff(title: impl Into<String>, unified_diff: String) -> ApprovalPreviewSection {
    ApprovalPreviewSection::Diff { title: title.into(), unified_diff, partial: None }
}

fn caution(text: impl Into<String>) -> ApprovalPreviewSection {
    ApprovalPreviewSection::Warning { level: ApprovalPreviewWarningLevel::Caution, text: text.into() }
}
