//! Not a port: the JSON the hand-written and flattened serde shapes of `wire`, `delegation` and `idle_compaction` give.

use super::*;
use crate::api_pkg::agent_chat::idle_compaction::IdleCompactionTab;
use crate::api_pkg::agent_chat::usage_limit::UsageLimitAction;
use serde::de::DeserializeOwned;
use serde_json::json;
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

#[test]
fn remote_bodies_lose_their_socket_trusted_fields() {
    let left = |body: Value| rt::json::stringify(&body);
    assert_eq!(left(strip_remote_turn_fields(json!({ "a": 1, "causedBy": null, "b": 2, "c": 3 }))), r#"{"a":1,"b":2,"c":3}"#);
    assert_eq!(left(strip_remote_merge_back_fields(json!({ "causedBy": {}, "cause": 1 }))), r#"{"cause":1}"#);
    assert_eq!(left(strip_remote_interrupt_fields(json!({ "cause": {}, "commandId": "c", "cascade": false }))), r#"{"commandId":"c"}"#);
    assert_eq!(left(strip_remote_turn_fields(json!(["causedBy"]))), r#"["causedBy"]"#);
}

#[test]
fn refusals_are_told_apart() {
    let refusal = |code: &str, message: &str, detail: Value| is_deadline_refusal(&json!({ "code": code, "message": message, "detail": detail }));
    assert!(refusal("COMMAND_REJECTED", "x", json!({ "reason": "deadline" })));
    assert!(refusal("COMMAND_REJECTED", "Start timed out after 30000ms", Value::Null));
    assert!(!refusal("COMMAND_REJECTED", "Start timed out after 30000ms.", json!({ "reason": "other" })));
    assert!(!refusal("HOST_UNAVAILABLE", "Start timed out after 30000ms", json!({ "reason": "deadline" })));
    assert!(!is_deadline_refusal(&Value::Null));

    let gone = |code, message: &str| is_thread_gone_stream_error(&AgentChatStreamErrorLine { code, message: message.into() });
    assert!(gone(Some(AgentChatErrorCode::ThreadNotFound), "x"));
    assert!(!gone(Some(AgentChatErrorCode::HostUnavailable), "Thread 't' was not found."));
    assert!(gone(None, "Thread 't' was not found."));
    assert!(!gone(None, "Thread '' was not found."));
}

#[test]
fn an_output_window_is_told_from_the_whole_join() {
    let window = json!({ "toolUseId": "u", "text": "x", "offset": 0, "totalBytes": 9, "nextOffset": 1, "complete": true, "truncated": false });
    assert!(is_thread_item_output_window(&window));
    let with = |key: &str, value: Value| {
        let mut body = window.clone();
        body[key] = value;
        is_thread_item_output_window(&body)
    };
    assert!(with("offset", json!(3.0)));
    for (key, value) in [("offset", json!(-1)), ("totalBytes", json!(1.5)), ("nextOffset", Value::Null), ("offset", json!(9_007_199_254_740_992_i64)), ("text", json!(1))] {
        assert!(!with(key, value.clone()), "{key}: {value}");
    }
    assert!(!is_thread_item_output_window(&json!({ "toolUseId": "u", "output": "x" })));
    assert!(!is_thread_item_output_window(&json!([])));
}

fn read<T: DeserializeOwned>(value: Value) -> T {
    json::from_value(value).unwrap()
}

/// TS only casts the summary fields another version's daemon or host wrote: an odd one costs itself, never the tab.
#[test]
fn an_odd_summary_field_costs_only_itself() {
    let tab: IdleCompactionTab = read(json!({
        "id": "s1", "hasPendingApprovals": "yes", "hasPendingUserInput": true, "backgroundLiveness": "dreaming", "chatSessionStatus": "napping",
        "latestTurn": { "turnId": "t1", "state": "completed" }, "goal": { "objective": "g", "status": "active" }, "lineage": { "relation": "clone" },
        "pendingMerges": [{ "parentSessionId": "s1", "state": "queued" }, { "parentSessionId": "s1", "state": "lost" }, 4], "workflowOwned": 1,
        "delegateView": { "model": 3, "preview": { "kind": "result", "text": "done", "at": "now" } },
    }));
    assert_eq!((tab.has_pending_approvals, tab.has_pending_user_input), (None, Some(true)));
    assert_eq!((tab.background_liveness, tab.chat_session_status, tab.lineage, tab.workflow_owned), (None, Some(ThreadSessionStatus::Unknown("napping")), None, None));
    assert_eq!(tab.latest_turn.as_ref().unwrap().as_ref().unwrap().turn_id.as_deref(), Some("t1"));
    assert!(!tab.goal.as_ref().unwrap().as_ref().unwrap().continuing);
    assert_eq!(tab.pending_merges.as_ref().unwrap().len(), 1);
    let view = tab.delegate_view.as_ref().unwrap().as_ref().unwrap();
    assert_eq!((view.model.as_deref(), view.preview.as_ref().unwrap().text.as_str()), (None, "done"));
}

/// The same for the answers another version's host or daemon gives.
#[test]
fn an_odd_answer_field_costs_only_itself() {
    let status: AgentHostStatusResponse = read(json!({
        "state": "molting", "pid": "7", "generation": 2.0,
        "pendingRestart": { "reason": "code", "restartsAt": null, "blockers": [{ "threadId": "t", "kind": "daydream", "stoppable": "no" }, null] },
        "retiringHosts": [{ "generation": 1, "threads": [{ "threadId": "t" }, 3] }], "stuckAdoptions": "none",
    }));
    assert_eq!((status.state, status.pid, status.generation), (AgentHostStatusState::Error, None, Some(2)));
    let restart = status.pending_restart.unwrap();
    assert_eq!((restart.reason.as_str(), restart.restarts_at), ("code", Some(None)));
    let [blocker] = restart.blockers.as_slice() else { panic!("{:?}", restart.blockers) };
    assert_eq!((blocker.thread_id.as_str(), blocker.kind, blocker.stoppable), ("t", AgentHostRestartBlockerKind::Work, None));
    assert_eq!(status.retiring_hosts.unwrap()[0].threads.len(), 1);
    assert_eq!(status.stuck_adoptions, None);

    let diff: TurnDiffResponse = read(json!({ "diff": "+one", "toTurnCount": "2" }));
    assert_eq!(diff, TurnDiffResponse { from_turn_count: 0, to_turn_count: 0, diff: "+one".into() });
    let sent: ReplySubscriptionResponse = read(json!({ "subscriptionId": "r", "commandId": "c", "delivery": "sent", "seq": "x" }));
    assert_eq!((sent.delivery, sent.seq), (ReplySubscriptionDelivery::Sent, None));

    let page: ThreadHistoryPage = read(json!({ "threadId": "t", "turns": [{ "turnId": "t1", "ordinal": 4 }, "odd"], "page": { "beforeCursor": 9 }, "seq": 5 }));
    assert_eq!((page.turns.len(), page.turns[0].ordinal, page.turns[0].rewindable), (1, 4, false));
    assert_eq!((page.page, page.seq), (ThreadHistoryPageBounds::default(), 5));
}

/// A reply is not lost, nor called complete, because a field beside it is odd. What it is (`outcome`) must read.
#[test]
fn an_odd_wait_answer_keeps_its_reply() {
    let answer: ReplyWaitResponse = read(json!({ "outcome": "replied", "state": "evaporated", "reply": "done", "emptyReply": "no", "error": 5 }));
    let expected =
        ReplyWaitResponse::Replied { turn_id: None, state: ReplyWaitTurnState::Failed, reply: Some("done".into()), empty_reply: false, error: None };
    assert_eq!(answer, expected);
    assert!(json::from_value::<ReplyWaitResponse>(json!({ "outcome": "vanished" })).is_err());
}

/// A dropped row takes its `after` with it: every other row keeps its own place.
#[test]
fn an_odd_row_leaves_the_frame_with_its_place() {
    let row = json!({
        "kind": "message", "id": "m2", "role": "assistant", "text": "hi", "turnId": null, "streaming": false, "createdAt": "a", "updatedAt": "b",
    });
    let frame = json!({ "kind": "agent-rows", "seq": 3, "agentIds": ["a", 1], "items": ["odd", row], "after": ["x", null, "z"] });
    let AgentChatStreamFrame::AgentRows(frame) = read(frame) else { panic!("not rows") };
    assert_eq!((frame.seq, frame.agent_ids, frame.truncated), (3, vec!["a".to_owned()], false));
    assert_eq!(frame.items.iter().map(ThreadItem::id).collect::<Vec<_>>(), ["m2"]);
    assert_eq!(frame.after, [None, Some("z".to_owned())]);
}

/// Only a line with NO `code` is told by its wording: a code this build does not know is some other failure.
#[test]
fn a_stream_error_with_an_unknown_code_is_not_a_missing_thread() {
    let message = "Thread 't' was not found.";
    let gone = |line: Value| is_thread_gone_stream_error(&read(line));
    assert!(gone(json!({ "kind": "error", "message": message })));
    assert!(gone(json!({ "kind": "error", "code": "THREAD_NOT_FOUND" })));
    assert!(!gone(json!({ "kind": "error", "code": "THREAD_ON_FIRE", "message": message })));
    assert!(!gone(json!({ "kind": "error", "code": null, "message": message })));
}
