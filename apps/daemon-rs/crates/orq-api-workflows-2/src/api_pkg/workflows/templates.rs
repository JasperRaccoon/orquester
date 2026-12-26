//! Port of packages/api/src/workflows/templates.ts
//!
//! Automated workflows: starter templates (spec §7.1's empty state), the owner's own examples. [`build_template`] answers a
//! `CreateWorkflowRequest` the rail POSTs as is; every template is created DISABLED, so nothing runs before the user has read it.
//!
//! The chains name models by slug, and validation matches slugs exactly against the host's live catalogue. A static slug can go
//! stale (Claude's catalogue lists `opus[1m]`, not `opus`), so the Claude blocks name `default`, the slug Claude's catalogue always
//! lists, probed or not, and a client with the live catalogue re-resolves each entry when it instantiates a template.
use super::types::CreateWorkflowRequest;

rt::string_enum! {
    /// A starter template.
    pub enum WorkflowTemplateId {
        NightlyAgent = "nightly-agent",
        JiraFixer = "jira-fixer",
        ReleaseReviewer = "release-reviewer",
    }
}

/// A starter template's card.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
pub struct WorkflowTemplateInfo {
    pub id: WorkflowTemplateId,
    pub title: &'static str,
    pub description: &'static str,
}

pub const WORKFLOW_TEMPLATES: &[WorkflowTemplateInfo] = &[
    WorkflowTemplateInfo {
        id: WorkflowTemplateId::NightlyAgent,
        title: "Nightly agent task",
        description: "Every night at 02:00, an agent tidies the project: failing tests, small fixes, clear commits.",
    },
    WorkflowTemplateInfo {
        id: WorkflowTemplateId::JiraFixer,
        title: "Jira ticket fixer",
        description: "Every 15 minutes, read new Jira tickets; when there are any, Claude fixes them and the tickets move to Done.",
    },
    WorkflowTemplateInfo {
        id: WorkflowTemplateId::ReleaseReviewer,
        title: "Release-tag reviewer",
        description: "When a v* tag is pushed, Codex reviews everything since the previous release.",
    },
];

/// Where a template's workflow runs.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BuildTemplateOptions {
    /// The project the workflow targets (`<workspacesDir>/<ws>/<project>`).
    pub project_path: String,
    /// IANA zone for schedules: the creating browser's.
    pub timezone: String,
}

/// The create request for a starter template.
pub fn build_template(id: WorkflowTemplateId, opts: &BuildTemplateOptions) -> CreateWorkflowRequest {
    todo!()
}
