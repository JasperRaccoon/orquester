//! Port of apps/daemon/src/agent-host/checkpoints/baseline-dispatch.test.ts
//!
//! §5.4 "On `turn.started`: capture the baseline …": WHEN that happens. The baseline must be the tree as it was BEFORE the turn. Capturing it only from
//! the runtime `turn.started`, on a queue, leaves an unbounded window in which anything the agent (or the provider's own session start) writes folds
//! into the baseline, and the turn's numstat then silently under-reports those files. T3 captures from the domain turn-start for exactly this reason
//! (`CheckpointReactor.ensurePreTurnBaselineFromDomainTurnStart`).
use crate::support::{command, ingest};
use orq_agent_host_1::agent_host::services::{CaptureTurnEndInput, CheckpointService};
use orq_agent_host_2::agent_host::orchestration::testing::{TestHostOptions, TestThreadInput, create_test_host};
use orq_agent_host_boxes_1::agent_host::adapter::AgentAdapter;
use orq_agent_host_checkpoints_1::agent_host::checkpoints::refs::checkpoint_ref_for_thread_turn;
use orq_agent_host_checkpoints_1::agent_host::checkpoints::service::{CheckpointServiceOptions, create_checkpoint_service};
use orq_agent_host_checkpoints_1::agent_host::checkpoints::test_support::create_temp_repo;
use orq_api_agent_chat_13::api_pkg::agent_chat::AgentChatCommandName;
use rt::{Error, Promise, json};
use serde_json::json;
use std::rc::Rc;

/// R5 #6: the pre-turn baseline is captured before the provider is asked
#[rt::test]
async fn the_pre_turn_baseline_is_captured_before_the_provider_is_asked() {
    let repo = Rc::new(create_temp_repo().await.unwrap());
    let host = create_test_host(TestHostOptions::default());
    repo.write("tracked.txt", "before the turn\n").await.unwrap();
    repo.git(&["add", "tracked.txt"]).await.unwrap();
    repo.git(&["commit", "-qm", "initial"]).await.unwrap();
    let checkpoints = create_checkpoint_service(CheckpointServiceOptions { git_env: repo.git_env.clone(), ..Default::default() });
    host.checkpoints.replacement.replace(Some(checkpoints.clone()));
    let (original, writes) = (host.adapter.original(), repo.clone());
    host.adapter.overrides.start_session.set(Rc::new(move |input| {
        let (original, writes) = (original.clone(), writes.clone());
        rt::spawn(async move {
            writes.write("tracked.txt", "provider startup changed this\n").await?;
            original.start_session(input).await
        })
    }));
    let thread_id = host.create_thread(TestThreadInput { cwd: Some(repo.dir.clone()), ..Default::default() }).await.unwrap();
    let turn = async |command_id: &str, input: &str| {
        command(&host, &thread_id, AgentChatCommandName::Turn, json!({ "commandId": command_id, "input": input })).await;
        host.settle().await.unwrap();
    };
    let checkpoint = |turn_count| checkpoint_ref_for_thread_turn(&thread_id, turn_count).unwrap();
    let tracked_at = async |turn_count| repo.git_read_only(&["show", &format!("{}:tracked.txt", checkpoint(turn_count))]).await.unwrap();

    turn("cmd-1", "hello").await;
    assert_eq!(tracked_at(0).await, "before the turn\n");
    let completed = checkpoints
        .capture_turn_end(CaptureTurnEndInput {
            thread_id: thread_id.clone(),
            cwd: repo.dir.clone(),
            turn_id: Some("turn-1".to_owned()),
            assistant_message_id: None,
            ..Default::default()
        })
        .await
        .unwrap()
        .expect("a checkpoint");
    assert_eq!(json::to_value(&completed.files), json!([{ "path": "tracked.txt", "additions": 1, "deletions": 1 }]));
    let ready = json!({ "session": { "status": "ready", "activeTurnId": null } });
    ingest(&host, &thread_id, "first-turn-complete", "thread.session-set", ready).await;

    turn("cmd-2", "next turn").await;
    repo.write("tracked.txt", "unfinished second turn\n").await.unwrap();
    turn("cmd-3", "steer").await;
    assert_eq!(tracked_at(1).await, "provider startup changed this\n");
    assert_eq!(
        repo.git_read_only(&["for-each-ref", "--format=%(refname)", &checkpoint(2)]).await.unwrap(),
        "",
        "a steer must not publish a partially completed turn checkpoint"
    );
    host.stop().await.unwrap();
    repo.cleanup().await.unwrap();
}

/// R5 #6: a baseline failure never blocks the turn
#[rt::test]
async fn a_baseline_failure_never_blocks_the_turn() {
    let host = create_test_host(TestHostOptions::default());
    let thread_id = host.create_thread(TestThreadInput::default()).await.unwrap();
    host.checkpoints.capture_baseline.set(Rc::new(|_| Promise::resolved(Err(Error::new("git exploded")))));

    command(&host, &thread_id, AgentChatCommandName::Turn, json!({ "commandId": "cmd-1", "input": "hello" })).await;
    host.settle().await.unwrap();

    assert_eq!(host.adapter.last_turn().expect("the turn was sent anyway").input, "hello");
    host.stop().await.unwrap();
}
