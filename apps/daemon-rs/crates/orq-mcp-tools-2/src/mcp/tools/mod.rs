pub mod desktop_preview;
pub mod desktops;
pub mod saved_prompts;
pub mod secret_files;
pub mod step_report;
pub mod workflow_preview;

#[cfg(test)]
mod direct_testing;

use orq_api_5::api_pkg::{AgentRuntimeMode, ApprovalPreviewSection};
use orq_mcp_catalog_1::mcp::catalog::contract::ThreadCaller;

fn is_full_access(caller: &ThreadCaller) -> bool {
    caller.runtime_mode == AgentRuntimeMode::FullAccess
}

/// A code section that names no language.
fn plain_code(title: impl Into<String>, text: impl Into<String>) -> ApprovalPreviewSection {
    ApprovalPreviewSection::Code { title: title.into(), language: None, text: text.into(), partial: None, sha256: None }
}
