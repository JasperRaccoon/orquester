//! Port of apps/daemon/src/mcp/tools/notify.test.ts
use crate::assert_matches_re;
use crate::support::*;
use mcp_sdk::types::CallToolResult;
use orq_api_agent_chat_13::api_pkg::agent_chat::RuntimeMode;
use orq_config_3::config_pkg::AgentAdapterId;
use orq_mcp_3::mcp::testing::FakeDaemonApi;
use orq_mcp_catalog_1::mcp::catalog::contract::{ThreadCaller, ToolCaller};
use serde_json::{Value, json};
use std::rc::Rc;

fn caller() -> ThreadCaller {
    ThreadCaller { agent_id: AgentAdapterId::Codex, runtime_mode: RuntimeMode::ApprovalRequired, ..chat_of("") }
}

async fn notify(api: &Rc<FakeDaemonApi>, who: impl Into<ToolCaller>, args: Value) -> CallToolResult {
    execute(&approvals(None), api, who, "notify_user", args).await
}

/// notify_user posts the push for the calling chat (its own session), in every mode and while planning
#[rt::test]
async fn posts_the_push_for_the_calling_chat() {
    let api = FakeDaemonApi::new();
    api.serve("POST", "/api/push/notify", 200, json!({ "sent": 2 }));
    for who in [caller(), ThreadCaller { planning: true, ..caller() }, ThreadCaller { workflow_owned: true, ..caller() }] {
        let result = notify(&api, who, json!({ "title": "Tests pass", "body": "Ready for review" })).await;
        assert_eq!(ok(&result), json!({ "sent": 2 }));
    }
    let bodies: Vec<Value> = calls(&api).iter().map(|call| call["body"].clone()).collect();
    assert_eq!(bodies, vec![json!({ "title": "Tests pass", "body": "Ready for review", "sessionId": "me" }); 3]);
    // External callers name no chat.
    notify(&api, EXTERNAL, json!({ "title": "Done" })).await;
    assert_eq!(last_call(&api)["body"], json!({ "title": "Done" }));
}

/// notify_user: caps are the contract's, and the daemon's RATE_LIMITED passes through
#[rt::test]
async fn caps_and_the_rate_limit() {
    let api = FakeDaemonApi::new();
    let limited = json!({ "code": "RATE_LIMITED", "message": "Too many notifications: try again in 300 s.", "retryAfterSeconds": 300 });
    api.serve("POST", "/api/push/notify", 429, limited);
    assert_matches_re!(refused(&notify(&api, caller(), json!({ "title": "Again" })).await, "RATE_LIMITED"), r"300 s");
    for args in [
        json!({ "title": "" }),
        json!({ "title": "x".repeat(121) }),
        json!({ "title": "ok", "body": "y".repeat(301) }),
        json!({ "title": "ok", "sessionId": "other" }),
    ] {
        refused(&notify(&api, caller(), args).await, "INVALID_ARGUMENT");
    }
    // A title with nothing visible once flattened is refused before the daemon is asked (no rate slot taken).
    let before = calls(&api).len();
    refused(&notify(&api, caller(), json!({ "title": "\u{202e}\u{200b}\u{7}" })).await, "INVALID_ARGUMENT");
    assert_eq!(calls(&api).len(), before);
}
