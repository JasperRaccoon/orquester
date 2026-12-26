//! Port of apps/daemon/src/workflows/expression-preview.ts
//!
//! The expression preview (`POST /api/workflows/:id/expression-preview`): renders `{{ … }}` templates the way a block would, against
//! data already on record (a past run's outputs and/or the workflow's pinned outputs). Nothing runs and nothing is written.
//!
//! The context is the engine's: `nodes` holds every FINISHED block by name, `input` is the output of the block's live upstream (one
//! source as is, several as `{ [name]: output }`; in a workflow with no trigger, a starting block reads the run's input), and
//! trigger/run/project/workflow are as a run gives them. Taking a block's point of view leaves that block and everything after it out
//! of `nodes`. Pinned outputs replace recorded ones as a test run seeds them (a block that finishes on "success", never the block
//! itself).
//!
//! Secret values never leave: the context's DATA is redacted before rendering (a value `| json` or `| upper` transforms would no
//! longer match a pass over the text), while block names and the roots' own fields stay keys as the engine gives them;
//! `{{ secrets.X }}` renders as `«secret:X»`, and what is rendered (text, value, warnings, errors) is redacted once more. A render
//! stops at the byte cap.
use indexmap::IndexMap;
use orq_api_5::api_pkg::{
    PreviewWorkflowExpressionRequest, PreviewWorkflowExpressionResponse, Workflow, WorkflowExpressionPreviewRunSource, WorkflowNode, WorkflowRun,
};
use rt::date::Date;
use rt::json::Value;
use rt::{LocalBoxFuture, Result};
use std::rc::Rc;

/// The run a preview reads, and how its whole outputs are fetched (the run may hold previews only).
#[derive(Clone)]
pub struct ExpressionPreviewRun {
    pub run: Rc<WorkflowRun>,
    /// `Requested`, `ReachedNode` or `Latest`.
    pub how: WorkflowExpressionPreviewRunSource,
    /// Why this run was taken over a newer one, for the notes.
    pub note: Option<String>,
    /// A block's whole output (its output file when the run kept a preview), by node id. `None` is JS `undefined`.
    pub output: Rc<dyn Fn(&str) -> LocalBoxFuture<'static, Result<Option<Value>>>>,
}

/// What [`preview_expressions`] reads.
#[derive(Clone)]
pub struct ExpressionPreviewInput<'a> {
    pub workflow: &'a Workflow,
    pub request: &'a PreviewWorkflowExpressionRequest,
    /// The block whose point of view is taken, or `None`.
    pub node: Option<&'a WorkflowNode>,
    pub source: Option<&'a ExpressionPreviewRun>,
    /// Resolved secret values (name → value): redacted, never returned.
    pub secrets: &'a IndexMap<String, String>,
    pub now: Date,
}

/// Renders the request's templates. Fails only when a whole output cannot be fetched.
pub async fn preview_expressions(input: ExpressionPreviewInput<'_>) -> Result<PreviewWorkflowExpressionResponse> {
    todo!("{}", input.workflow.id)
}
