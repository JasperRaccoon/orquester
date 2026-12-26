//! Port of apps/daemon/src/workflows/summary.ts
//!
//! A workflow's rail row (`WorkflowSummary`, spec §7.1, §8.1): ONE derivation for every place a summary is built (the list route, the
//! `workflow.upserted` event, and the engine's `summarize`, which delegates here, adding its live trigger state).
use orq_api_5::api_pkg::{ValidateWorkflowOptions, Workflow, WorkflowRunSummary, WorkflowSummary, WorkflowSummaryErrors};
use rt::date::Date;
use std::rc::Rc;

/// A trigger's live state. `None` is absent, `Some(None)` is null.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TriggerState {
    pub next_run_at: Option<Option<String>>,
    pub last_poll_at: Option<Option<String>>,
    pub last_error: Option<Option<String>>,
}

/// `Pick<RunStore, "latestForWorkflow" | "activeForWorkflow">`; `Rc<FileRunStore>` coerces to `Rc<dyn RunSummaries>`.
pub trait RunSummaries {
    /// The workflow's newest run.
    fn latest_for_workflow(&self, workflow_id: &str) -> Option<WorkflowRunSummary>;
    /// The workflow's queued and running runs.
    fn active_for_workflow(&self, workflow_id: &str) -> Vec<WorkflowRunSummary>;
}

/// What [`build_workflow_summary`] reads.
#[derive(Clone)]
pub struct WorkflowSummaryDeps {
    pub run_store: Rc<dyn RunSummaries>,
    /// The engine's live trigger state (schedule cursors, git poller), when it runs: `(workflow_id, node_id)`.
    pub trigger_state: Option<Rc<dyn Fn(&str, &str) -> Option<TriggerState>>>,
    /// How a project-repo trigger names the project; derived from the definition when absent.
    pub project_name: Option<String>,
    /// Validation context (secret names, saved prompt ids, workflow ids, agent catalogue) for the errors.
    pub validation: Option<ValidateWorkflowOptions>,
    /// "Today" for the next-run text.
    pub now: Option<Date>,
}
impl WorkflowSummaryDeps {
    /// The run store alone.
    pub fn new(run_store: Rc<dyn RunSummaries>) -> Self {
        Self { run_store, trigger_state: None, project_name: None, validation: None, now: None }
    }
}

/// A workflow's errors as its rail row carries them: the count, the first few, how many are left out. Cached per definition and validation
/// context: the rail lists every workflow on each `GET` and on every event, and the errors validate the whole workflow.
pub fn summary_errors_of(workflow: &Workflow, options: &ValidateWorkflowOptions) -> WorkflowSummaryErrors {
    todo!("{} {options:?}", workflow.id)
}

/// The rail row.
pub fn build_workflow_summary(workflow: &Workflow, deps: &WorkflowSummaryDeps) -> WorkflowSummary {
    todo!("{} {}", workflow.id, deps.validation.is_some())
}
