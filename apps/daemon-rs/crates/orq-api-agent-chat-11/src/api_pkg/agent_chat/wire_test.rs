//! Not a port: the JSON the hand-written and flattened serde shapes of `wire`, `delegation` and `idle_compaction` give.

use super::*;
use crate::api_pkg::agent_chat::idle_compaction::IdleCompactionTab;
use crate::api_pkg::agent_chat::usage_limit::UsageLimitAction;
use serde::de::DeserializeOwned;
use std::fmt::Debug;

fn same<T: Serialize + DeserializeOwned + PartialEq + Debug>(text: &str) -> T {
    let value: T = serde_json::from_str(text).unwrap();
    assert_eq!(serde_json::to_string(&value).unwrap(), text);
    value
}

#[test]
fn frames_keep_their_kind_first_and_read_back() {
    let live: AgentChatStreamFrame = same(r#"{"kind":"synchronized","hostInstanceId":"h","streamId":"s"}"#);
    assert_eq!(live.kind(), "synchronized");
    let rows: AgentChatStreamFrame = same(r#"{"kind":"agent-rows","seq":3,"agentIds":["a"],"items":[],"after":[null,"x"],"truncated":true}"#);
    assert!(matches!(rows, AgentChatStreamFrame::AgentRows(ref frame) if frame.truncated));
    same::<AgentChatStreamFrame>(r#"{"kind":"history-import","progress":{"phase":"reading","done":0,"total":null}}"#);
    same::<AgentChatStreamFrame>(
        r#"{"kind":"event","seq":2,"event":{"eventId":"e","threadId":"t","occurredAt":"o","commandId":null,"causationEventId":null,"metadata":{},"type":"thread.reverted","payload":{"turnCount":1},"seq":2}}"#,
    );
    same::<AgentChatStreamErrorLine>(r#"{"kind":"error","code":"THREAD_NOT_FOUND","message":"m"}"#);
    assert!(serde_json::from_str::<AgentChatStreamFrame>(r#"{"kind":"other"}"#).is_err());
}

#[test]
fn null_and_absent_stay_apart() {
    let tab: IdleCompactionTab = same(
        r#"{"id":"s1","hasPendingApprovals":false,"backgroundLiveness":null,"latestTurn":{"turnId":"t1","state":"completed","startedAt":null,"completedAt":null},"goal":null,"lineage":{"relation":"fork"}}"#,
    );
    assert_eq!((tab.background_liveness, tab.delegate_view.clone()), (Some(None), None));
    same::<ReplyWaitResponse>(r#"{"outcome":"replied","turnId":null,"state":"completed","emptyReply":true}"#);
    same::<ReplyWaitResponse>(r#"{"outcome":"notify","reason":"needs-input","willNotify":true}"#);
    same::<ReplyWaitResponse>(r#"{"outcome":"closed"}"#);
    same::<InterruptCommandBody>(
        r#"{"commandId":"c","cause":{"kind":"parent-stopped","parentSessionId":"p","parentTitle":"T","action":"closed"},"cascade":false}"#,
    );
}

#[test]
fn routes_encode_their_ids() {
    let raw = agent_chat_command_path(":id", AgentChatCommandName::TaskStop);
    assert_eq!(rt::uri::decode_uri_component(&raw).unwrap(), "/api/sessions/:id/task/stop");
    for name in AGENT_CHAT_COMMAND_NAMES {
        assert_eq!(agent_chat_command_path("s1", *name), format!("/api/sessions/s1/{name}"));
    }
    assert_eq!(agent_chat_routes::usage_limit("s1", UsageLimitAction::DismissFailover), "/api/sessions/s1/usage-limit/dismiss-failover");
    assert_eq!(agent_chat_routes::mcp_app("t1", "item 1", McpAppOperation::CallTool), "/api/sessions/t1/mcp-apps/item%201/call-tool");
    assert_eq!(agent_chat_routes::visual("s/1", "a"), "/api/agent-visuals/s%2F1/a");
}
