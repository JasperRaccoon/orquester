//! Port of packages/api/src/workflows/references.ts
//!
//! Automated workflows: what a definition references. THE rules for "a workflow runs another as a sub-workflow", "a workflow
//! uses a saved prompt" and "a workflow uses an Agent Profile". One source for the daemon's reference index
//! (`workflows/reference_index`), the MCP's previews and the saved-prompt rows.
use super::types::{WorkflowNode, WorkflowProject};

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
    todo!()
}

/// THE rule for "a workflow references a saved prompt" (one source for the tools and the saved-prompt list rows'
/// `usedByWorkflows`): an agent block (a disabled one too, it is still part of the definition) whose prompt is
/// `{kind: "saved", promptId}`. The id, or `None` for any other block.
pub fn saved_prompt_id_of_node(node: &WorkflowNode) -> Option<&str> {
    todo!()
}

/// Every saved-prompt id the given agent blocks reference, in block order, each once.
pub fn saved_prompt_ids_of<'a>(nodes: impl IntoIterator<Item = &'a WorkflowNode>) -> Vec<String> {
    todo!()
}

/// THE rule for "a workflow uses an Agent Profile" (spec 2026-10-18 §5.5; one source for the reference index and the profile
/// delete guard): an agent block (a disabled one too) whose `config.profileId` names one. The id, or `None` for any other block.
pub fn session_profile_id_of_node(node: &WorkflowNode) -> Option<&str> {
    todo!()
}
