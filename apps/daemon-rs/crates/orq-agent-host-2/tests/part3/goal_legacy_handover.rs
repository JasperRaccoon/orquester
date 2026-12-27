//! Port of apps/daemon/src/agent-host/orchestration/goal-legacy-handover.test.ts
//!
//! Goals §5.7, the other half of a legacy handover. A host from before the goal hold cannot pause a goal, so the daemon stopped a Codex goal thread's
//! session at a turn boundary to let the deploy go ahead, the goal still active in Codex's own store. The next host takes those threads
//! (`POST /goals/resume-sessions`) and resumes each session WITHOUT a turn, after its gate: Codex continues the goal by itself.
//!
//! Fake adapters only; the store is shared between the two hosts, as the appdir is across a real restart.
use crate::common::*;
use orq_agent_chat_2::agent_chat::supervisor::legacy_goal_turn_of;

fn codex_host(from: Option<&TestHost>, open_gate: Option<bool>) -> TestHost {
    let options = ScriptedAdapterOptions { goal_command: answers(|_| Ok(GoalCommandResult::default())), ..Default::default() };
    let codex = goal_adapter(AgentAdapterId::Codex, Some(host_goals()), options);
    create_test_host(TestHostOptions {
        adapters: adapters(&[&codex]),
        store: from.map(|host| host.store.clone()),
        launch_configs: from.map(|host| host.launch_configs.clone()),
        open_gate,
        ..Default::default()
    })
}

/// The old host's side: a Codex thread that ran a turn (so it has a resume cursor), whose session the daemon then stopped.
async fn stopped_goal_thread() -> TestHost {
    let first = codex_host(None, None);
    first
        .create_thread(TestThreadInput {
            account_id: Some("acc1".into()),
            home: Some(AccountHomeKind::Account),
            home_path: Some("/homes/acc1".into()),
            ..on("codex")
        })
        .await
        .unwrap();
    say(&first, THREAD, "work").await;
    run(&first, THREAD, "session/stop", json!({})).await;
    assert!(!first.adapter.has_session(THREAD), "the handover stopped the session");
    first.stop().await.unwrap();
    first
}
fn provider_calls(host: &TestHost) -> Vec<String> {
    call_order(&host.adapter, &[ScriptedCallKind::StartSession, ScriptedCallKind::SendTurn, ScriptedCallKind::GoalCommand])
}
async fn take(host: &TestHost, thread_ids: &[&str]) -> Vec<String> {
    let thread_ids: Vec<String> = thread_ids.iter().map(|id| (*id).to_owned()).collect();
    host.orchestrator.resume_goal_sessions_after_handover(&thread_ids).await.unwrap()
}

/// "resumes each session without a turn, after the gate, and clears the mark"
#[rt::test]
async fn resumes_each_session_without_a_turn_after_the_gate_and_clears_the_mark() {
    let first = stopped_goal_thread().await;
    let next = codex_host(Some(&first), Some(false));
    assert_eq!(take(&next, &[THREAD]).await, [THREAD]);
    assert!(head(&next, THREAD).resume_goal_after_restart, "marked for the resume");
    next.settle().await.unwrap();
    assert!(provider_calls(&next).is_empty(), "nothing before the gate");

    next.orchestrator.open_gate();
    next.settle().await.unwrap();
    assert_eq!(provider_calls(&next), ["startSession"], "the session comes back, and never a turn");
    assert_eq!(next.adapter.last_start().unwrap().resume_cursor, Some(json!({ "cursor": "turn-1" })), "the same conversation");
    assert!(next.adapter.has_session(THREAD));
    assert!(!head(&next, THREAD).resume_goal_after_restart, "the mark is spent");
    next.stop().await.unwrap();
}

/// "takes only threads it knows: an unknown id, an unsafe one or a repeat is skipped"
#[rt::test]
async fn takes_only_threads_it_knows() {
    let first = stopped_goal_thread().await;
    let next = codex_host(Some(&first), None);
    assert_eq!(take(&next, &[THREAD, "thread-missing", "../escape", THREAD]).await, [THREAD]);
    next.settle().await.unwrap();
    assert_eq!(provider_calls(&next), ["startSession"], "one resume, for the one thread it knows");
    assert!(!next.store.heads.borrow().contains_key("thread-missing"), "no runtime was made up for an unknown id");
    next.stop().await.unwrap();
}

/// "takes nothing once the host has begun to stop"
#[rt::test]
async fn takes_nothing_once_the_host_has_begun_to_stop() {
    let first = stopped_goal_thread().await;
    let next = codex_host(Some(&first), None);
    next.orchestrator.mark_threads_for_continuation().await.unwrap();
    assert!(take(&next, &[THREAD]).await.is_empty());
    next.settle().await.unwrap();
    assert!(provider_calls(&next).is_empty());
    next.stop().await.unwrap();
}

/// "the legacy goal reader accepts the host's actual readThread response and turn identity"
///
/// The snapshot's envelope and turn rows are the same on the host the deploy replaces (commit 66691b0): a turn the host never saw a command for is
/// adopted without a `userMessageId`.
#[rt::test]
async fn the_legacy_goal_reader_accepts_the_hosts_actual_read_thread_response() {
    let host = codex_host(None, None);
    host.create_thread(on("codex")).await.unwrap();
    say(&host, THREAD, "set yourself a goal").await;
    // The provider moved the thread's session: a turn started by itself, or one settling.
    let moved = async |turn_id: Option<&str>| {
        let status = if turn_id.is_some() { "running" } else { "ready" };
        session_set(&host, THREAD, json!({ "status": status, "activeTurnId": turn_id })).await;
        host.settle().await.unwrap();
    };
    moved(None).await;

    // Codex continues by itself: two turns, each starting as the last one ends.
    host.clock.advance(40);
    moved(Some("goal-2")).await;
    host.clock.advance(60_000);
    moved(None).await;
    host.clock.advance(40);
    moved(Some("goal-3")).await;
    let read = host.orchestrator.read_thread(THREAD, None, Default::default()).await.unwrap();
    let turn = legacy_goal_turn_of(&to_value(&read)).unwrap();
    assert!(turn.goal_loop, "a goal loop");
    assert_eq!(turn.turn_id.as_deref(), Some("goal-3"));
    assert_eq!(turn.started_at, Some(now_ms(&host)));
    host.stop().await.unwrap();
}
