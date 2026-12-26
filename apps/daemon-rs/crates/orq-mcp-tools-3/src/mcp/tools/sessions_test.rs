//! What sessions.test.ts does not cover; that suite is ported in orq-mcp-6.
use super::sessions_family;
use orq_api_agent_chat_13::api_pkg::agent_chat::agent_chat_routes;
use orq_contracts_1::mcp::daemon_api_contract::{DaemonMethod, DaemonResponse};
use orq_mcp_3::mcp::fixtures::{chat_summary, snapshot};
use orq_mcp_3::mcp::testing::FakeDaemonApi;
use orq_mcp_catalog_1::mcp::catalog::contract::{CallContext, CallTurn, ScopeContext, ToolCaller};
use rt::abort::AbortController;
use rt::json::{self, Value};
use serde_json::json;
use std::rc::Rc;

/// TS only casts the lineage answer: one without `pendingMerges` or `lineage` still answers the session, and a merge of an odd shape is
/// passed on as it is.
#[rt::test]
async fn get_session_answers_whatever_the_lineage_read_leaves_out() {
    let api = FakeDaemonApi::new();
    let ok = |body: Value| DaemonResponse { status: 200, body };
    api.on(DaemonMethod::Get, "/api/sessions", ok(json::to_value(&[chat_summary()])))
        .on(DaemonMethod::Get, &agent_chat_routes::thread("c1"), ok(json!({ "kind": "snapshot", "thread": json::to_value(&snapshot()) })))
        .on(DaemonMethod::Get, "/api/registry", ok(json!({})))
        .on(DaemonMethod::Get, "/api/agent/providers", ok(json!({ "providers": [] })))
        .on(DaemonMethod::Get, "/api/agent-accounts", ok(json!({ "accounts": [] })));
    let tool = sessions_family().iter().find(|tool| tool.name == "get_session").unwrap().clone();
    for (answer, lineage, deliveries) in [
        (json!({ "children": [] }), json!({ "children": [] }), None),
        (
            json!({ "lineage": null, "parent": null, "children": [], "pendingMerges": ["odd"] }),
            json!({ "parent": null, "children": [] }),
            Some(json!(["odd"])),
        ),
    ] {
        api.on(DaemonMethod::Get, &agent_chat_routes::lineage("c1"), ok(answer));
        let scope = ScopeContext { api: api.clone(), signal: AbortController::new().signal(), now: Rc::new(|| 0), caller: ToolCaller::External };
        let args = json!({ "sessionId": "c1" }).as_object().unwrap().clone();
        let result = tool.run(args, CallContext::new(scope, CallTurn::external())).await.unwrap();
        let result = result.as_object().unwrap();
        assert_eq!(result["session"]["id"], "c1");
        assert_eq!(result["lineage"], lineage);
        assert_eq!(result.get("pendingDeliveries"), deliveries.as_ref());
    }
}
