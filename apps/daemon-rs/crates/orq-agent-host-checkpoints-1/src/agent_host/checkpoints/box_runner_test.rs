//! Port of apps/daemon/src/agent-host/checkpoints/box-runner.test.ts
//!
//! Checkpoints of a box project: every git command runs in the box (`create_box_git_runner`), the refs land in the box's repository. The "box"
//! is `local_box_connection()` over a real temporary repository; the service's own runner is given a PATH without git, so a command that ran
//! here instead of in the box would fail the test.
use super::*;
use crate::agent_host::checkpoints::test_support::{create_temp_repo, ref_names};
use orq_agent_host_orchestration_1::agent_host::checkpoints::box_git::{BoxGitRunnerInput, create_box_git_runner};
use orq_api_5::api_pkg::{BoxPathParams, box_methods};
use orq_boxes_1::boxes::contracts::{BoxConnectionExt, BoxRequestOptions};
use orq_boxes_client_1::boxes::testing::{LocalBoxConnectionOptions, local_box_connection};

/// a box project's checkpoints are captured and diffed by git in the box
#[rt::test]
async fn a_box_projects_checkpoints_run_git_in_the_box() {
    let repo = create_temp_repo().await.unwrap();
    repo.write("a.txt", "alpha\n").await.unwrap();
    repo.git(&["add", "a.txt"]).await.unwrap();
    repo.git(&["commit", "-q", "-m", "initial"]).await.unwrap();

    let base = local_box_connection(LocalBoxConnectionOptions::default());
    let box_runner = create_box_git_runner(BoxGitRunnerInput { connection: base.clone(), path: repo.git_env["PATH"].clone() });
    let dir = repo.dir.clone();
    let service = create_checkpoint_service(CheckpointServiceOptions {
        // Nothing may run here: this PATH has no git.
        git_env: Env::from([("PATH".to_owned(), "/nonexistent".to_owned()), ("HOME".to_owned(), repo.git_env["HOME"].clone())]),
        runner_for: Some(Rc::new(move |cwd| {
            let runner = (cwd == dir).then(|| box_runner.clone());
            Box::pin(async move { Ok(runner) })
        })),
        ..Default::default()
    });

    let (thread_id, cwd, turn_id) = ("t1".to_owned(), repo.dir.clone(), Some("turn-1".to_owned()));
    let baseline = service
        .capture_baseline(CaptureBaselineInput {
            thread_id: thread_id.clone(),
            cwd: cwd.clone(),
            turn_id: turn_id.clone(),
            turn_count: Some(0),
            ..Default::default()
        })
        .await
        .unwrap();
    assert!(baseline.is_some());
    repo.write("b.txt", "bravo\n").await.unwrap();
    let summary = service
        .capture_turn_end(CaptureTurnEndInput {
            thread_id: thread_id.clone(),
            cwd: cwd.clone(),
            turn_id,
            assistant_message_id: Some("m1".to_owned()),
            turn_count: Some(1),
            ..Default::default()
        })
        .await
        .unwrap()
        .unwrap();
    assert_eq!(summary.status, CheckpointStatus::Ready);
    assert_eq!(summary.files.iter().map(|file| file.path.as_str()).collect::<Vec<_>>(), ["b.txt"]);
    let namespace = checkpoint_ref_namespace("t1").unwrap();
    assert_eq!(ref_names(&repo, &namespace).await.unwrap(), [format!("{namespace}/turn/0"), format!("{namespace}/turn/1")]);
    let diff = service
        .read_turn_diff(ReadTurnDiffInput { thread_id, cwd, from_turn_count: 0, to_turn_count: 1, ..Default::default() })
        .await
        .unwrap();
    assert!(diff.contains("+bravo"), "{diff}");
    // The capture's temp index lived in the box's git dir and is gone.
    let leftovers = repo.git_read_only(&["rev-parse", "--git-common-dir"]).await.unwrap();
    let path = format!("{}/{}", repo.dir, leftovers.trim());
    let listed = base.request(box_methods::FsReaddir, BoxPathParams { path }, BoxRequestOptions::default()).await.unwrap();
    let names: Vec<&str> = listed.iter().map(|entry| entry.name.as_str()).collect();
    assert!(names.contains(&"HEAD"), "{names:?}");
    assert!(!names.iter().any(|name| name.starts_with("orq-checkpoint-index-")), "{names:?}");
    repo.cleanup().await.unwrap();
}
