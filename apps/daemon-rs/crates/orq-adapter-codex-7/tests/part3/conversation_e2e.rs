//! Port of apps/daemon/src/mcp/tools/conversation.e2e.test.ts
//!
//! Delegate result delivery through the real reply router and lineage queue. The full review/notify/wait/exchange workflow is owned by
//! `scenarios.rs`.
use crate::assert_match;
use crate::support::*;
use orq_adapter_codex_7::mcp::testing::scenario_world::{ChatSeed, SettleOptions, WorkspaceSeed, out, scenario_world};
use orq_api_agent_chat_13::api_pkg::agent_chat::{RuntimeMode, parse_thread_message};

/// "a delegate's final reply is its result, delivered to the parent; the delegate is refused merge-back"
#[rt::test]
async fn a_delegates_final_reply_is_delivered_to_the_parent() {
    let seed = WorkspaceSeed { projects: [("jaspersito".to_owned(), vec!["orquester".to_owned()])].into(), ..Default::default() };
    let w = scenario_world(seed).await.unwrap();
    let lead = ChatSeed {
        project: w.project("jaspersito/orquester"),
        title: Some("Lead".to_owned()),
        runtime_mode: Some(RuntimeMode::FullAccess),
        ..Default::default()
    };
    w.host.add_chat("claude", lead);
    w.host.user_turn("claude", "Split the work.");
    let args = json!({ "prompt": "Write the migration.", "delegate": true });
    let delegated = w.uncarded("claude", "create_session", args).await.unwrap();
    assert_eq!(delegated.is_error, None, "{}", out(&delegated));
    let task = string(&out(&delegated)["sessionId"]);
    let tab = rt::json::to_value(&w.host.tab(&task).unwrap());
    assert_eq!(tab["lineage"]["relation"], "delegate");
    w.drain().await.unwrap();
    let refused = out(&w.uncarded(&task, "merge_back_session", json!({ "text": "Here it is." })).await.unwrap());
    assert_eq!(refused["code"], "INVALID_ARGUMENT");
    assert_match!(refused["message"], "delivered to your parent automatically");
    w.host.settle("claude", "Delegated.", SettleOptions::default());
    w.host.settle(&task, "Migration written: 0042_auth.sql.", SettleOptions::default());
    w.drain().await.unwrap();
    let result = w.host.posts_to("claude");
    assert_eq!(result.len(), 1);
    assert_match!(parse_thread_message(&string(&result[0]["input"])).unwrap().body, r"0042_auth\.sql");
    w.close().await.unwrap();
}
