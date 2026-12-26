//! Port of packages/api/src/workflows/references.ts
//!
//! Automated workflows: what a definition references. THE rules for "a workflow runs another as a sub-workflow", "a workflow
//! uses a saved prompt" and "a workflow uses an Agent Profile". One source for the daemon's reference index
//! (`workflows/reference_index`), the MCP's previews and the saved-prompt rows.
use rt::json;

use super::types::{AgentPrompt, WorkflowNode, WorkflowNodeConfig, WorkflowProject};

/// What one definition names: its project, its blocks' overrides, its sub-workflows.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WorkflowMembers {
    /// Existing project paths, as stored (absolute).
    pub projects: Vec<String>,
    /// A temporary project's workspace (one per run, not created yet).
    pub pending_workspaces: Vec<String>,
    /// Workflow ids `workflow` blocks run.
    pub child_ids: Vec<String>,
}

/// The members of `{ project?, nodes? }`; no nodes: `&[]`.
pub fn members_of(project: Option<&WorkflowProject>, nodes: &[WorkflowNode]) -> WorkflowMembers {
    let mut members = WorkflowMembers::default();
    match project {
        Some(WorkflowProject::Existing { project_path, .. }) => members.projects.push(project_path.clone()),
        Some(WorkflowProject::Temp { workspace, .. }) => members.pending_workspaces.push(workspace.clone()),
        Some(WorkflowProject::Other(_)) | None => {}
    }
    for node in nodes {
        if let Some(path) = json::non_empty(node.project_override.as_deref()) {
            members.projects.push(path.to_owned());
        }
        if let WorkflowNodeConfig::Workflow(config) = &node.config
            && !config.workflow_id.is_empty()
        {
            members.child_ids.push(config.workflow_id.clone());
        }
    }
    members
}

/// THE rule for "a workflow references a saved prompt" (one source for the tools and the saved-prompt list rows'
/// `usedByWorkflows`): an agent block (a disabled one too, it is still part of the definition) whose prompt is
/// `{kind: "saved", promptId}`. The id, or `None` for any other block.
pub fn saved_prompt_id_of_node(node: &WorkflowNode) -> Option<&str> {
    match &node.config {
        WorkflowNodeConfig::Agent(config) => match &config.prompt {
            AgentPrompt::Saved { prompt_id, .. } => Some(prompt_id),
            AgentPrompt::Text { .. } | AgentPrompt::Other(_) => None,
        },
        _ => None,
    }
}

/// Every saved-prompt id the given agent blocks reference, in block order, each once.
pub fn saved_prompt_ids_of<'a>(nodes: impl IntoIterator<Item = &'a WorkflowNode>) -> Vec<String> {
    let mut ids: Vec<String> = Vec::new();
    for id in nodes.into_iter().filter_map(saved_prompt_id_of_node) {
        if !ids.iter().any(|seen| seen == id) {
            ids.push(id.to_owned());
        }
    }
    ids
}

/// THE rule for "a workflow uses an Agent Profile" (spec 2026-10-18 §5.5; one source for the reference index and the profile
/// delete guard): an agent block (a disabled one too) whose `config.profileId` names one. The id, or `None` for any other block.
pub fn session_profile_id_of_node(node: &WorkflowNode) -> Option<&str> {
    match &node.config {
        WorkflowNodeConfig::Agent(config) => json::non_empty(config.profile_id.as_deref()),
        _ => None,
    }
}
