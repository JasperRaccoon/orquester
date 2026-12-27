//! Port of apps/daemon/src/mcp/tools/step-report.ts
//!
//! Catalog family module `step-report` (`report_step_result`): spec 2026-11-10 §5.2, §8.
//!
//! Chat audience only. Every chat sees it (there is no per-chat tool switch), but it succeeds only for the current session of a running
//! pass of an agent block that declared outcomes/outputs: the daemon finds that pass from the calling chat (the request's agent
//! principal), never from an argument. Act tier with nothing for the gate to classify, so it never opens a card: a workflow-owned chat
//! has no Admin tier at all.
use super::workflow_preview::expect_workflow_ok;
use mcp_sdk::types::CallToolResult;
use orq_api_5::api_pkg::{ToolsetId, WORKFLOW_LIMITS, workflow_routes};
use orq_contracts_1::mcp::daemon_api_contract::{DaemonMethod, DaemonRequestOptions};
use orq_mcp_1::mcp::errors::ToolError;
use orq_mcp_catalog_1::mcp::catalog::contract::{
    AnyOrquesterTool, Audience, CallContext, MUTATING, OrquesterTool, ScopeClaim, Tier, ToolAnnotations, ToolResultKind, ToolSpec, define_tool,
};
use rt::json::{self, Map, Value};
use serde::{Deserialize, Serialize};
use std::rc::Rc;
use zod::z;

/// What the agent reads back on success (§5.2): the tool does not end the turn itself.
pub const STEP_REPORT_RECORDED: &str = "Recorded. End your turn now.";

/// The arguments, and the route's body as they stand.
#[derive(Deserialize, Serialize)]
struct ReportArgs {
    #[serde(skip_serializing_if = "Option::is_none")]
    outcome: Option<String>,
    summary: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    outputs: Option<Map<String, Value>>,
}

fn report_step_result() -> AnyOrquesterTool {
    let spec = ToolSpec {
        name: "report_step_result".to_owned(),
        title: "Report a workflow step's result".to_owned(),
        description: "A workflow step's result, when its prompt asks for it, as your last action. A wrong call is refused with what is allowed: call again to fix it.".to_owned(),
        input: z::shape([
            ("outcome", z::string().max(40).optional().describe("One of the step's outcome ids.")),
            ("summary", z::string().max(WORKFLOW_LIMITS.report_summary_chars).describe("What you did and found.")),
            ("outputs", z::record_of(z::unknown()).optional().describe("The step's declared outputs.")),
        ]),
        audiences: vec![Audience::Chat],
        toolset: ToolsetId::ChatExtras,
        tier: Tier::Act.into(),
        annotations: ToolAnnotations { idempotent_hint: Some(true), open_world_hint: Some(false), ..MUTATING },
        result_kind: ToolResultKind::Text,
    };
    // No project, session or turn: nothing for the gate to card (never an approval card, §5.2).
    let scope = async |_: ReportArgs, _| Ok(ScopeClaim { writes: true, ..Default::default() });
    let run = async |args: ReportArgs, ctx: CallContext| {
        if ctx.caller.thread().is_none() {
            return Err(ToolError::new("TOOL_NOT_FOUND", "report_step_result is a chat tool.").into());
        }
        // The executor binds the caller's agent principal: the route finds the step from it.
        let opts = DaemonRequestOptions { body: Some(json::to_value(&args)), ..Default::default() };
        expect_workflow_ok::<Value>(ctx.api.request(DaemonMethod::Post, workflow_routes::STEP_REPORT, opts).await?)?;
        Ok(CallToolResult::text(STEP_REPORT_RECORDED))
    };
    define_tool(OrquesterTool::new(spec, scope, run).with_chat_note("Then end your turn."))
}

thread_local! {
    static FAMILY: Rc<[AnyOrquesterTool]> = Rc::from([report_step_result()]);
}

/// This family in the catalog (`catalog/mod.rs`): every call returns the same tools.
pub fn step_report_family() -> Rc<[AnyOrquesterTool]> {
    FAMILY.with(Rc::clone)
}

#[cfg(test)]
#[path = "step_report_test.rs"]
mod step_report_test;
