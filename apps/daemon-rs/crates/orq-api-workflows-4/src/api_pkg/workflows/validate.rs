//! Port of packages/api/src/workflows/validate.ts
//!
//! Automated workflows, validation (spec §7.2). One function for the daemon (on every write) and the MCP (`validate_workflow`).
//! Errors block ENABLING, not saving, except schema errors, which the daemon cannot store. Warnings (a secret in a prompt,
//! untrusted trigger text in a prompt) never block. Codes are stable: clients key help text and UI on them.
//!
//! The definition is parsed piecewise (the record, then each node, then each edge), so one broken block reports its own problem
//! while every other block is still checked.
use std::rc::Rc;

use orq_api_workflows_2::api_pkg::workflows::types::{Workflow, WorkflowProblem, WorkflowProblemSeverity};
use rt::json::Value;

/// One chat agent of a [`WorkflowAgentCatalog`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WorkflowAgentCatalogEntry {
    /// Registry refId (claude, codex, grok, opencode).
    pub id: String,
    /// `Some(false)` when the agent is known but not usable on this host (not installed).
    pub enabled: Option<bool>,
    /// The model slugs the provider lists; `None` (or empty) when that catalogue is not loaded yet (a provider still being
    /// probed): a model is then only warned about.
    pub models: Option<Vec<String>>,
}

/// The host's agent catalogue, for the agent blocks' chains: every chat agent the registry knows and the model slugs its provider
/// lists. Built through `to_workflow_agent_catalog` (`agent_catalog`), so every caller judges a chain alike. Given only once the
/// registry could be read.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WorkflowAgentCatalog {
    pub agents: Vec<WorkflowAgentCatalogEntry>,
}

/// The options of [`validate_workflow`]: what the host knows. An absent list is not checked against.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ValidateWorkflowOptions {
    /// The host's agent catalogue: a chain entry naming an agent it does not know is an error (`unknown_agent`); a model its loaded
    /// catalogue does not list an error (`unknown_model`), a warning while that catalogue is empty or unknown. Without it nothing
    /// is checked. Shared: one reading serves many validations.
    pub catalog: Option<Rc<WorkflowAgentCatalog>>,
    /// Secret names visible to this workflow (global + its own); unknown `secrets.X` warns only when given.
    pub secret_names: Option<Vec<String>>,
    /// Saved prompt ids; an unknown one warns only when given.
    pub saved_prompt_ids: Option<Vec<String>>,
    /// Agent Profile ids (spec 2026-10-18 §5.5); an agent block naming one not among them warns (`unknown_profile`: its runs would
    /// fail), only when given.
    pub session_profile_ids: Option<Vec<String>>,
    /// Workflow ids; an unknown sub-workflow warns only when given.
    pub known_workflow_ids: Option<Vec<String>>,
    /// A save (or a check of one): an "every N" schedule preset whose N does not divide the hour (day) is an ERROR. Without it (a
    /// stored definition being run or summarised) only a warning, so a workflow saved before the rule keeps running.
    pub strict_schedule_intervals: Option<bool>,
}

/// The answer of [`validate_workflow`].
#[derive(Clone, Debug, PartialEq)]
pub struct ValidateWorkflowResult {
    /// The parsed definition (defaults applied) when it passes the schema, else `None`.
    pub workflow: Option<Workflow>,
    pub problems: Vec<WorkflowProblem>,
}

/// True when any problem is an error (enabling is refused).
pub fn has_workflow_errors(problems: &[WorkflowProblem]) -> bool {
    problems.iter().any(|problem| problem.severity == WorkflowProblemSeverity::Error)
}

/// Validate a definition, as JSON (a stored [`Workflow`] is serialised first). Never fails: what is wrong is in `problems`.
pub fn validate_workflow(input: &Value, opts: &ValidateWorkflowOptions) -> ValidateWorkflowResult {
    todo!()
}
