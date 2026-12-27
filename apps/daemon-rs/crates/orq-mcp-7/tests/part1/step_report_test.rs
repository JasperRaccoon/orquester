//! Port of apps/daemon/src/mcp/tools/step-report.test.ts
use crate::assert_matches_re;
use crate::support::*;
use mcp_sdk::types::CallToolResult;
use orq_api_5::api_pkg::workflow_routes;
use orq_api_agent_chat_13::api_pkg::agent_chat::RuntimeMode;
use orq_mcp_3::mcp::testing::FakeDaemonApi;
use orq_mcp_catalog_1::mcp::catalog::contract::{Audience, ThreadCaller, Tier};
use orq_mcp_catalog_2::mcp::catalog::catalog_for;
use orq_mcp_tools_2::mcp::tools::step_report::STEP_REPORT_RECORDED;
use serde_json::{Value, json};
use std::rc::Rc;

fn caller() -> ThreadCaller {
    ThreadCaller { thread_id: "step-chat".into(), title: "Nightly · Review".into(), workflow_owned: true, ..chat_of("/w/ws/app") }
}

/// No approval port: a call that needed a card would fail here; this tool never asks for one.
async fn report(api: &Rc<FakeDaemonApi>, who: ThreadCaller, args: Value) -> CallToolResult {
    execute(&approvals(None), api, who, "report_step_result", args).await
}

/// report_step_result is chat-only, Act tier, never Admin
#[rt::test]
async fn is_chat_only_and_act() {
    let chat = catalog_for(Audience::Chat);
    let tool = chat.iter().find(|tool| tool.name == "report_step_result").unwrap();
    assert_eq!(tool.tier.fixed(), Some(&Tier::Act));
    assert!(tool.admin_family.is_none());
    assert!(!catalog_for(Audience::External).iter().any(|tool| tool.name == "report_step_result"));
}

/// a step's chat records its report without a card — workflow-owned included — and is told to end its turn
#[rt::test]
async fn a_steps_chat_records_its_report() {
    let api = FakeDaemonApi::new();
    api.serve("POST", workflow_routes::STEP_REPORT, 200, json!({ "recorded": true }));
    let args = json!({ "outcome": "approved", "summary": "Looks good.", "outputs": { "pr_url": "https://x/1" } });
    for who in [caller(), ThreadCaller { workflow_owned: false, runtime_mode: RuntimeMode::ApprovalRequired, ..caller() }] {
        let result = report(&api, who, args.clone()).await;
        ok(&result);
        assert_eq!(block_text(&result, 0), STEP_REPORT_RECORDED);
        assert_eq!(STEP_REPORT_RECORDED, "Recorded. End your turn now.");
    }
    // The body names no session: the route takes the step from the caller's principal.
    assert_eq!(calls(&api).iter().map(|call| call["body"].clone()).collect::<Vec<_>>(), [args.clone(), args]);
}

/// the daemon's refusals reach the agent in its words: not a step, and every report problem with a hint
#[rt::test]
async fn the_daemons_refusals_reach_the_agent() {
    let api = FakeDaemonApi::new();
    let route = workflow_routes::STEP_REPORT;
    let not_a_step = "This chat is not a workflow step that reports a result.";
    api.serve("POST", route, 403, json!({ "error": { "code": "NOT_A_WORKFLOW_STEP", "message": not_a_step } }));
    let refusal = report(&api, ThreadCaller { workflow_owned: false, ..caller() }, json!({ "summary": "x" })).await;
    assert_eq!(refused(&refusal, "NOT_A_WORKFLOW_STEP"), not_a_step);

    let problems = "The report was not recorded:\n- outcome is required: one of `approved` or `changes_requested`.";
    api.serve("POST", route, 400, json!({ "error": { "code": "INVALID_REPORT", "message": problems } }));
    let invalid = refused(&report(&api, caller(), json!({ "summary": "x" })).await, "INVALID_REPORT");
    assert_matches_re!(invalid, r"one of `approved` or `changes_requested`\. Fix what is listed and call report_step_result again\.$");
}

/// arguments are checked strictly before the daemon is asked
#[rt::test]
async fn arguments_are_checked_strictly() {
    let api = FakeDaemonApi::new();
    for args in [
        json!({}),
        json!({ "summary": "x".repeat(2_001) }),
        json!({ "summary": "x", "outputs": [1] }),
        json!({ "summary": "x", "sessionId": "other" }),
    ] {
        refused(&report(&api, caller(), args).await, "INVALID_ARGUMENT");
    }
    assert_eq!(calls(&api).len(), 0);
}
