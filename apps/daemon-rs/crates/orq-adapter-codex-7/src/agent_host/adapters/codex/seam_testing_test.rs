//! The seam run for real: the orchestrator, the ingestion and the Codex adapter over the mock `codex app-server` (Node).
use super::{Cleanup, activities_of, orchestrated_codex};
use crate::agent_host::adapters::codex::testing::{MockChildApprovalTurn, MockChildItem, MockTurnScript};
use orq_api_agent_chat_13::api_pkg::agent_chat::{AgentChatCommandName, RuntimeEventType};
use serde_json::{Value, json};

async fn run_cleanups(cleanups: Vec<Cleanup>) {
    for cleanup in cleanups.into_iter().rev() {
        cleanup().await.unwrap();
    }
}

fn thread(cwd: &str) -> Value {
    json!({
        "threadId": "thread-1", "projectPath": cwd, "cwd": cwd, "title": "Codex", "refId": "codex", "accountId": "acc1", "home": "account",
        "modelSelection": { "model": "gpt-5.5" }, "runtimeMode": "approval-required",
    })
}

#[rt::test]
async fn a_text_turn_runs_to_its_end_and_the_peer_has_read_every_frame() {
    let mut cleanups = Vec::new();
    let host = orchestrated_codex(MockTurnScript::text("hello from the mock"), &mut cleanups).await.unwrap();
    let cwd = rt::os::tmpdir();
    host.orchestrator.create_thread(rt::json::from_value(thread(&cwd)).unwrap()).await.unwrap();
    let turn = json!({ "commandId": "c-turn", "input": "hi" });
    host.orchestrator.command("thread-1", AgentChatCommandName::Turn, turn).await.unwrap();
    host.wait_for_handled(|event| event.event_type() == RuntimeEventType::TurnCompleted).await;
    host.provider_barrier().await.unwrap();
    let methods: Vec<String> = host.received().unwrap().into_iter().filter_map(|frame| frame.method).collect();
    assert!(methods.iter().any(|method| method == "turn/start") && methods.last().unwrap() == "thread/turns/list", "{methods:?}");
    assert!(rt::json::stringify(&host.log()).contains("hello from the mock"));
    run_cleanups(cleanups).await;
}

#[rt::test]
async fn a_child_s_question_reaches_the_log_and_the_user_s_answer_the_child() {
    let mut cleanups = Vec::new();
    let script = MockTurnScript::ChildApproval(MockChildApprovalTurn::new("child-1", MockChildItem::Question));
    let host = orchestrated_codex(script, &mut cleanups).await.unwrap();
    let cwd = rt::os::tmpdir();
    host.orchestrator.create_thread(rt::json::from_value(thread(&cwd)).unwrap()).await.unwrap();
    let turn = json!({ "commandId": "c-turn", "input": "spawn an explorer" });
    host.orchestrator.command("thread-1", AgentChatCommandName::Turn, turn).await.unwrap();
    host.wait_for_handled(|event| event.event_type() == RuntimeEventType::UserInputRequested).await;
    assert!(activities_of(&host.log()).iter().any(|row| row.activity_kind == "user-input.requested"), "the child asked");
    let summary = rt::json::to_value(&host.orchestrator.summary("thread-1").unwrap());
    let question = summary["pendingRequests"].as_array().unwrap().iter().find(|request| request["kind"] == "question").unwrap();
    let request_id = &question["requestId"];
    let answer = json!({ "commandId": "c-answer", "requestId": request_id, "answers": { "branch": "main" } });
    host.orchestrator.command("thread-1", AgentChatCommandName::Answer, answer).await.unwrap();
    host.provider_barrier().await.unwrap();
    let answers = host.received().unwrap().into_iter().find_map(|frame| frame.result?.get("answers").cloned());
    assert_eq!(answers, Some(json!({ "branch": { "answers": ["main"] } })));
    run_cleanups(cleanups).await;
}
