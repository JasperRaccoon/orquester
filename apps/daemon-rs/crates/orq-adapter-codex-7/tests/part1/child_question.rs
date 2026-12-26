//! Port of apps/daemon/src/agent-host/adapters/codex/child-question.test.ts
//!
//! A collab child's QUESTION at the orchestrator seam (plan `2026-09-24-follow-ups-adapters-output-composer-history`, Task 3, fix round 2).
//!
//! The real chain, end to end: the orchestrator and the real ingestion, the real Codex adapter and session, and the scripted mock
//! `codex app-server`. A child asks the user a question; the parent's `wait` returns and the parent's turn settles with the card still open. On
//! every live `turn.completed` the orchestrator dismisses the native-callback questions of that turn (`settle_stranded_questions`, §6.2), in the
//! log only, because the provider's request is taken to have died with the turn. A child's request does not die with the PARENT's turn: a question
//! stamped with the parent's turn was swept there, and the child waited until a Stop. Turnless, it survives the parent's turn end, and the user's
//! answer reaches the child.
use crate::support::{Cleanups, cwd};
use orq_adapter_codex_7::agent_host::adapters::codex::seam_testing::{activities_of, orchestrated_codex};
use orq_adapter_codex_7::agent_host::adapters::codex::testing::{MockChildApprovalTurn, MockChildItem, MockParentSettles, MockTurnScript};
use orq_api_agent_chat_13::api_pkg::agent_chat::{AgentChatCommandName, RuntimeEventType};
use rt::json;
use serde_json::json;

/// survives the parent's turn end with its card open, and the user's answer reaches the child
#[rt::test]
async fn survives_the_parents_turn_end_and_the_answer_reaches_the_child() {
    let mut cleanups = Cleanups::default();
    let script = MockChildApprovalTurn { parent_settles: Some(MockParentSettles::WhileAsking), ..MockChildApprovalTurn::new("child-1", MockChildItem::Question) };
    let host = orchestrated_codex(MockTurnScript::ChildApproval(script), &mut cleanups.0).await.unwrap();
    let orchestrator = &host.orchestrator;
    let thread = json!({
        "threadId": "thread-1", "projectPath": cwd(), "cwd": cwd(), "title": "Codex", "refId": "codex", "accountId": "acc1", "home": "account",
        "modelSelection": { "model": "gpt-5.5" }, "runtimeMode": "approval-required"
    });
    orchestrator.create_thread(json::from_value(thread).unwrap()).await.unwrap();
    let turn = json!({ "commandId": "c-turn", "input": "spawn an explorer" });
    orchestrator.command("thread-1", AgentChatCommandName::Turn, turn).await.unwrap();

    // The child asks, then the parent's turn ends with the card still open. Wait until the host has HANDLED that end, the stranded-question sweep
    // included, which it does after the question, in the order they came.
    host.wait_for_handled(|event| event.event_type() == RuntimeEventType::TurnCompleted).await;
    orchestrator.drain().await.unwrap();

    let asked = activities_of(&host.log()).into_iter().find(|row| row.activity_kind == "user-input.requested").expect("the child asked");
    assert_eq!(asked.turn_id, None, "turnless: no turn's end sweeps it");
    let summary = json::to_value(&orchestrator.summary("thread-1").unwrap());
    let question = summary["pendingRequests"].as_array().unwrap().iter().find(|request| request["kind"] == "question");
    let question = question.expect("the child's card outlives the parent's turn");

    // The user answers: through the host, to the adapter, to the child.
    let answer = json!({ "commandId": "c-answer", "requestId": question["requestId"], "answers": { "branch": "main" } });
    orchestrator.command("thread-1", AgentChatCommandName::Answer, answer).await.unwrap();
    host.provider_barrier().await.unwrap();
    let answers = host.received().unwrap().into_iter().find_map(|frame| frame.result?.get("answers").cloned());
    assert_eq!(answers, Some(json!({ "branch": { "answers": ["main"] } })));
    host.wait_for_handled(|event| event.event_type() == RuntimeEventType::UserInputResolved).await;
    let summary = json::to_value(&orchestrator.summary("thread-1").unwrap());
    assert_eq!(summary["hasPendingUserInput"], false, "the card closed with the answer");
    cleanups.run().await;
}
