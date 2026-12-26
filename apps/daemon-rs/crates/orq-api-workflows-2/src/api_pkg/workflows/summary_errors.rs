//! Port of packages/api/src/workflows/summary-errors.ts
//!
//! Automated workflows: a summary row's error fields from a validation's problems. Apart from `validate` so a client reading
//! summaries (the rail, the sidebar) does not load the validator.
use super::types::WorkflowProblem;

/// `Pick<WorkflowSummary, "errorCount" | "errors" | "errorsOmitted">`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct WorkflowSummaryErrors {
    pub error_count: usize,
    pub errors: Option<Vec<WorkflowProblem>>,
    pub errors_omitted: Option<usize>,
}

/// A `WorkflowSummary`'s error fields from a validation: the count, the first errors (`WORKFLOW_SUMMARY_MAX_ERRORS`), and how many
/// of them are left out. `errors` / `errors_omitted` are absent when empty. One derivation for the daemon's rows and a client's own
/// row from a write answer.
pub fn workflow_summary_errors(problems: &[WorkflowProblem]) -> WorkflowSummaryErrors {
    todo!()
}
