//! Port of packages/api/src/workflows/outcomes.ts
//!
//! Automated workflows, an agent block's typed outcomes and outputs (spec 2026-11-10 §5): whether a block needs a report, how a
//! `report_step_result` call is checked against its declarations, and the handle a disabled or pinned block with outcomes takes
//! (§7.5). Pure; shared by the daemon (the engine and the tool) and the validator.
use std::borrow::Cow;

use orq_api_workflows_2::api_pkg::workflows::types::{ReportWorkflowStepRequest, WorkflowOutcomeDecl, WorkflowOutputDecl};
use orq_api_workflows_3::api_pkg::workflows::graph::NodeLike;
use orq_api_workflows_3::api_pkg::workflows::inputs::WorkflowTypedValueSpec;
use orq_config_3::config_pkg::AgentBlockConfig;
use rt::json::Value;
use serde::Serialize;

type Map = rt::json::Map<String, Value>;

/// What a block declares for its report (the agent config's `outcomes` / `outputs`). An [`AgentBlockConfig`] converts into it:
/// `report_required(&config.into())`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct StepReportDecl<'a> {
    pub outcomes: Option<Cow<'a, [WorkflowOutcomeDecl]>>,
    pub outputs: Option<Cow<'a, [WorkflowOutputDecl]>>,
}
impl<'a> From<&'a AgentBlockConfig> for StepReportDecl<'a> {
    fn from(config: &'a AgentBlockConfig) -> Self {
        Self { outcomes: config.outcomes.as_deref().map(Cow::Borrowed), outputs: config.outputs.as_deref().map(Cow::Borrowed) }
    }
}

/// The declarations of an agent block's config; other blocks declare none. Borrowed from a typed config, read out of a raw one.
pub fn step_report_decl<N: NodeLike + ?Sized>(node: &N) -> StepReportDecl<'_> {
    todo!()
}

/// A block that declared outcomes or outputs must report with `report_step_result` (§5.1).
pub fn report_required(decl: &StepReportDecl<'_>) -> bool {
    decl.outcomes.as_deref().is_some_and(|outcomes| !outcomes.is_empty())
        || decl.outputs.as_deref().is_some_and(|outputs| !outputs.is_empty())
}

/// An output's `required`: absent = true (unlike inputs).
pub fn output_required(output: &WorkflowOutputDecl) -> bool {
    output.required != Some(false)
}

/// An output's type in words, for the protocol block and the errors: `output_type_text(&decl)`.
pub fn output_type_text<'a>(output: impl Into<WorkflowTypedValueSpec<'a>>) -> String {
    todo!()
}

/// A `report_step_result` call's arguments, as the agent sent them: any JSON. An explicit `null` and an absent key read the same.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct StepReportArgs {
    pub outcome: Option<Value>,
    pub summary: Option<Value>,
    pub outputs: Option<Value>,
}
impl From<&Value> for StepReportArgs {
    /// From a request body nothing has checked; anything but an object holds no arguments.
    fn from(body: &Value) -> Self {
        let read = |key: &str| body.as_object().and_then(|body| body.get(key)).cloned();
        Self { outcome: read("outcome"), summary: read("summary"), outputs: read("outputs") }
    }
}
impl From<&ReportWorkflowStepRequest> for StepReportArgs {
    fn from(request: &ReportWorkflowStepRequest) -> Self {
        Self {
            outcome: request.outcome.clone().map(Value::String),
            summary: Some(Value::String(request.summary.clone())),
            outputs: request.outputs.clone().map(Value::Object),
        }
    }
}

/// A report that passed the check.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CheckedStepReport {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub outcome: Option<String>,
    /// Trimmed.
    pub summary: String,
    /// Coerced, in declared order; absent when the block declares no outputs.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub outputs: Option<Map>,
}

/// `Ok`: the report to store. `Err`: every problem, each naming what is allowed.
pub type StepReportCheck = Result<CheckedStepReport, Vec<String>>;

/// Check a report against the block's declarations (§5.2): the outcome is a declared id (required when outcomes are declared,
/// refused when none are), the summary is text of at most `report_summary_chars`, every required output is present, each output
/// fits its type (with §4.2's coercion) and enum values, there is no undeclared output, and the outputs are at most
/// `report_outputs_bytes` as JSON. Every problem is listed, each naming what is allowed.
pub fn check_step_report(decl: &StepReportDecl<'_>, args: &StepReportArgs) -> StepReportCheck {
    todo!()
}

/// The handle a disabled block passes through on (§7.5): a gate takes its first choice, an agent block with outcomes its first
/// outcome; every other block `success` (a trigger's only handle).
pub fn pass_through_handle(node: &(impl NodeLike + ?Sized)) -> String {
    todo!()
}

/// The handle a pinned output takes (§7.5): `success` for a block that has one; for an agent block with outcomes, the pin's
/// `outcome`, and for a gate its `choice` (each must be a declared id). `None` when the pin cannot stand in for the block (no
/// `success` handle, or a pin without a valid `outcome` / `choice`).
pub fn pinned_handle(node: &(impl NodeLike + ?Sized), value: &Value) -> Option<String> {
    todo!()
}

/// Why a pin on an agent block with outcomes cannot be used, or `None` when it can.
pub fn pinned_outcome_problem(node: &(impl NodeLike + ?Sized), value: &Value) -> Option<String> {
    todo!()
}
