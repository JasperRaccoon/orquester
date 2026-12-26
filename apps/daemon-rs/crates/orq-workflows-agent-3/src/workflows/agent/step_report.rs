//! Port of apps/daemon/src/workflows/agent/step-report.ts
//!
//! The agent block's reporting protocol (spec 2026-11-10 §5.3): the protocol block appended to a prompt when the block declares `outcomes` /
//! `outputs`, the one reminder turn sent when a turn settles without a report, and the block output's report fields (§5.4).
//!
//! Kept apart from the executor's state machine on purpose: the executor only asks "does this block report?", "what to append", "what to remind
//! with" and "what did it report?"; the loop work (spec §7.3, a follow-up turn into the previous pass's session) applies the same protocol again by
//! calling [`with_step_protocol`] on its own message.
//!
//! TS's `Pick<AgentBlockConfig, "outcomes" | "outputs">` is a [`StepReportDecl`]: `block_reports(&config.into())`.
use orq_api_5::api_pkg::{StepReportDecl, WorkflowStepReport, outcome_handle, report_required};
use serde::Serialize;
use serde_json::{Map, Value};

/// The block declares outcomes or outputs, so its agent must call `report_step_result`.
pub fn block_reports(config: &StepReportDecl<'_>) -> bool {
    report_required(config)
}

/// The protocol block (§5.3): the allowed outcomes with their descriptions, the outputs with their types, the call to make as the last action, and
/// not to end the turn to wait on background work.
pub fn step_protocol_block(config: &StepReportDecl<'_>) -> String {
    todo!()
}

/// A message plus the protocol block, when the block reports (else the message unchanged).
pub fn with_step_protocol(text: &str, config: &StepReportDecl<'_>) -> String {
    if block_reports(config) { format!("{text}\n\n{}", step_protocol_block(config)) } else { text.to_owned() }
}

/// The one reminder turn (§5.3): sent in the same session when a turn settled with no report.
pub fn reminder_message(config: &StepReportDecl<'_>) -> String {
    format!(
        "Your turn ended without a report. Call `report_step_result` now — it is required to finish this workflow step; without it the step fails.\n\n{}",
        step_protocol_block(config)
    )
}

/// The fields a report adds to the block's output (§5.4).
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct ReportOutputFields {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub outcome: Option<String>,
    pub summary: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub outputs: Option<Map<String, Value>>,
}

/// The fields `report` adds to the block's output (§5.4).
pub fn report_output_fields(report: &WorkflowStepReport) -> ReportOutputFields {
    ReportOutputFields { outcome: report.outcome.clone(), summary: report.summary.clone(), outputs: report.outputs.clone() }
}

/// The handle a reported block finishes on: its outcome's, else `success` (outputs only).
pub fn report_handle(report: &WorkflowStepReport) -> String {
    report.outcome.as_deref().map_or_else(|| "success".to_owned(), outcome_handle)
}

/// The `no_report` failure's message (§5.3).
pub fn no_report_message() -> &'static str {
    "The agent ended its turn twice without calling report_step_result (once after a reminder), so this step has no result."
}
