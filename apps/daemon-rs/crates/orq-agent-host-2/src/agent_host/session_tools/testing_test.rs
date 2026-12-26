//! The recording host checks itself: what a session launches with, a refresh, a call and its cancellation.
use super::*;
use orq_api_agent_chat_13::api_pkg::agent_chat::AgentAdapterId;
use rt::abort::AbortController;
use serde_json::json;

fn launch() -> SessionToolsLaunch {
    SessionToolsLaunch { agent: AgentAdapterId::Claude, home: "system".to_owned(), project: "/work/project".to_owned() }
}

fn call(name: &str, signal: Option<rt::abort::AbortSignal>) -> SessionToolsCallInput {
    SessionToolsCallInput { thread_id: "t1".to_owned(), name: name.to_owned(), arguments: json!({}), call_id: None, signal }
}

#[rt::test]
async fn a_live_session_takes_a_refresh_and_a_released_one_does_not() {
    let tools = recording_session_tools(None, RecordingSessionToolsOptions { deny: vec!["other".to_owned()], instructions: None });
    let told: Rc<RefCell<Vec<Vec<String>>>> = Rc::default();
    let seen = told.clone();
    let listener: LiveSessionToolsListener = Rc::new(move |next| {
        seen.borrow_mut().push(next.names.iter().cloned().collect());
        Box::pin(async { Ok(true) })
    });
    let session = tools.launch_in_process("t1", launch(), listener).await.unwrap();
    assert_eq!(session.prepared.deny, ["other"]);
    assert_eq!(session.prepared.instructions, TEST_INSTRUCTIONS);
    assert_eq!(session.prepared.names, *tools.known_names());
    let manifest = SessionToolsManifest { tools: vec!["echo".to_owned()], ..Default::default() };
    assert_eq!(tools.apply_manifest("t1", manifest.clone()).await, SessionToolsApplied::Live);
    assert_eq!(*told.borrow(), [["echo"]]);
    let source = tools.list_source("t1");
    assert_eq!(source.list().iter().map(|tool| tool.name.as_str()).collect::<Vec<_>>(), ["echo"]);
    assert!(source.accepts("wait_for_cancel") && !source.accepts("nothing"));
    session.release();
    assert!(tools.current("t1").is_none());
    assert_eq!(tools.apply_manifest("t1", manifest.clone()).await, SessionToolsApplied::NextStart);

    let grant = tools.issue("t1", launch()).await.unwrap();
    assert_eq!(grant.token, format!("test-credential-1-{}", "x".repeat(32)));
    assert_eq!(tools.apply_manifest("t1", manifest).await, SessionToolsApplied::NextIdle);
    grant.revoke();
    assert!(tools.grants.borrow()[0].revoked());
}

#[rt::test]
async fn a_call_is_recorded_and_wait_for_cancel_ends_with_its_signal() {
    let tools = recording_session_tools(None, RecordingSessionToolsOptions::default());
    let next = tools.next_call();
    assert_eq!(tools.call(call("echo", None)).await, CallToolResult::text("ran echo for t1"));
    assert_eq!(next.await.name, "echo");
    let turn = AbortController::new();
    let waiting = tools.call(call("wait_for_cancel", Some(turn.signal())));
    rt::promise::tick().await;
    assert!(!waiting.is_settled());
    turn.abort();
    assert_eq!(waiting.await, CallToolResult::error("cancelled"));
    assert_eq!(tools.calls.borrow().len(), 2);
}
