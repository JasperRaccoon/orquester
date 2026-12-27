use super::super::direct_testing::{Rig, reply, tool};
use super::{STEP_REPORT_RECORDED, step_report_family};
use orq_api_5::api_pkg::workflow_routes;
use orq_contracts_1::mcp::daemon_api_contract::DaemonMethod;
use orq_mcp_catalog_1::mcp::catalog::contract::{ThreadCaller, Tier, ToolCaller};
use serde_json::json;

#[rt::test]
async fn a_steps_chat_records_its_report_and_reads_the_daemons_refusals() {
    let (rig, report) = (Rig::new(&["ws/app"]), tool(step_report_family(), "report_step_result"));
    let chat = || ThreadCaller { workflow_owned: true, ..rig.chat("ws/app") }.into();
    rig.api.on(DaemonMethod::Post, workflow_routes::STEP_REPORT, reply(200, json!({ "recorded": true })));
    let full = json!({ "outcome": "approved", "summary": "Looks good.", "outputs": { "pr_url": "https://x/1" } });
    let recorded = rig.call(&report, full.clone(), chat()).await.unwrap();
    assert_eq!((recorded.tier, recorded.scope.writes, recorded.scope.projects.len()), (Tier::Act, true, 0));
    assert_eq!(recorded.result, json!([{ "type": "text", "text": STEP_REPORT_RECORDED }]));
    rig.call(&report, json!({ "summary": "x" }), chat()).await.unwrap();
    // The body names no session: the route takes the step from the caller's principal.
    assert_eq!(rig.api.calls.borrow().iter().map(|call| call.body.clone().unwrap()).collect::<Vec<_>>(), [full, json!({ "summary": "x" })]);

    let refusal = |code: &str, message: &str| json!({ "error": { "code": code, "message": message } });
    let not_a_step = ("NOT_A_WORKFLOW_STEP", "This chat is not a workflow step that reports a result.");
    rig.api.on(DaemonMethod::Post, workflow_routes::STEP_REPORT, reply(403, refusal(not_a_step.0, not_a_step.1)));
    assert_eq!(rig.refused(&report, json!({ "summary": "x" }), chat()).await, (not_a_step.0.to_owned(), not_a_step.1.to_owned()));
    let required = "The report was not recorded:\n- outcome is required: one of `approved` or `changes_requested`.";
    rig.api.on(DaemonMethod::Post, workflow_routes::STEP_REPORT, reply(400, refusal("INVALID_REPORT", required)));
    let (code, message) = rig.refused(&report, json!({ "summary": "x" }), chat()).await;
    assert_eq!((code.as_str(), message), ("INVALID_REPORT", format!("{required} Fix what is listed and call report_step_result again.")));
    assert_eq!(rig.refused(&report, json!({ "summary": "x" }), ToolCaller::External).await.0, "TOOL_NOT_FOUND");
}
