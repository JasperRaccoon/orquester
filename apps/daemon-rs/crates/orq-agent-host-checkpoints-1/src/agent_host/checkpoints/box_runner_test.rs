//! Port of apps/daemon/src/agent-host/checkpoints/box-runner.test.ts
//!
//! Checkpoints of a box project: every git command runs in the box (`create_box_git_runner`), the refs land in the box's repository. The "box"
//! is `local_box_connection()` over a real temporary repository; the service's own runner is given a PATH without git, so a command that ran
//! here instead of in the box would fail the test.
use super::*;
use crate::agent_host::checkpoints::test_support::{TempRepo, create_temp_repo, ref_names, tree_paths};
use orq_agent_host_orchestration_1::agent_host::checkpoints::box_git::{BoxGitRunnerInput, create_box_git_runner, is_box_gone};
use orq_api_5::api_pkg::{BoxOs, BoxPathParams, box_methods, box_path_map_for, box_to_host_path};
use orq_boxes_1::boxes::contracts::{BoxConnection, BoxConnectionExt, BoxExecOptions, BoxRequestOptions};
use orq_boxes_client_1::boxes::testing::{LocalBoxConnection, LocalBoxConnectionOptions, local_box_connection};
use orq_boxes_sync_1::boxes::sync::testing::{MappedBoxConnectionOptions, mapped_box_connection};
use orq_config_3::config_pkg::boxes_store_path;
use rt::fs::{self, MkdirOptions, RmOptions};
use rt::path;
use rt::testing::temp_dir;

/// A project with one commit, whose git runs in a box. Removed after the test.
struct BoxProject {
    repo: TempRepo,
    runner: Rc<dyn GitRunner>,
}
impl Drop for BoxProject {
    fn drop(&mut self) {
        let _ = fs::sync::rm(&path::dirname(&self.repo.dir), RmOptions::RECURSIVE_FORCE);
    }
}
impl BoxProject {
    /// A checkpoint service whose git for `dir` runs in the box and nowhere else.
    fn service_at(&self, dir: &str) -> Rc<dyn CheckpointService> {
        let (dir, runner) = (dir.to_owned(), self.runner.clone());
        create_checkpoint_service(CheckpointServiceOptions {
            // Nothing may run here: this PATH has no git.
            git_env: Env::from([("PATH".to_owned(), "/nonexistent".to_owned()), ("HOME".to_owned(), self.repo.git_env["HOME"].clone())]),
            runner_for: Some(Rc::new(move |cwd| {
                let runner = (cwd == dir).then(|| runner.clone());
                Box::pin(async move { Ok(runner) })
            })),
            ..Default::default()
        })
    }
}

async fn box_project(connection: Rc<dyn BoxConnection>) -> BoxProject {
    let repo = create_temp_repo().await.unwrap();
    repo.write("a.txt", "alpha\n").await.unwrap();
    repo.git(&["add", "a.txt"]).await.unwrap();
    repo.git(&["commit", "-q", "-m", "initial"]).await.unwrap();
    let runner = create_box_git_runner(BoxGitRunnerInput { connection, path: repo.git_env["PATH"].clone() });
    BoxProject { repo, runner }
}

fn baseline_of(thread_id: &str, cwd: &str, turn_count: i64) -> CaptureBaselineInput {
    CaptureBaselineInput { thread_id: thread_id.to_owned(), cwd: cwd.to_owned(), turn_count: Some(turn_count), ..Default::default() }
}
fn refs_input(cwd: &str) -> DeleteThreadRefsInput {
    DeleteThreadRefsInput { thread_id: "t1".to_owned(), cwd: cwd.to_owned() }
}

/// The names in the local directory `path` that a capture's temporary index has.
async fn index_leftovers(connection: &LocalBoxConnection, path: String) -> Vec<String> {
    let listed = connection.request(box_methods::FsReaddir, BoxPathParams { path }, BoxRequestOptions::default()).await.unwrap();
    let names: Vec<String> = listed.into_iter().map(|entry| entry.name).collect();
    assert!(names.iter().any(|name| name == "HEAD"), "{names:?}");
    names.into_iter().filter(|name| name.starts_with("orq-checkpoint-index-")).collect()
}

/// "a box project's checkpoints are captured and diffed by git in the box"
#[rt::test]
async fn a_box_projects_checkpoints_run_git_in_the_box() {
    let base = local_box_connection(LocalBoxConnectionOptions::default());
    let project = box_project(base.clone()).await;
    let repo = &project.repo;
    let service = project.service_at(&repo.dir);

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
    assert_eq!(ref_names(repo, &namespace).await.unwrap(), [format!("{namespace}/turn/0"), format!("{namespace}/turn/1")]);
    let diff = service
        .read_turn_diff(ReadTurnDiffInput { thread_id, cwd, from_turn_count: 0, to_turn_count: 1, ..Default::default() })
        .await
        .unwrap();
    assert!(diff.contains("+bravo"), "{diff}");
    // The capture's temp index lived in the box's git dir and is gone.
    let leftovers = repo.git_read_only(&["rev-parse", "--git-common-dir"]).await.unwrap();
    assert_eq!(index_leftovers(&base, format!("{}/{}", repo.dir, leftovers.trim())).await, [""; 0]);
}

/// "a capture in a Windows box names its temporary index by the box's path, also in a linked worktree"
#[rt::test]
async fn a_capture_in_a_windows_box_names_its_index_by_the_boxs_path() {
    let paths = box_path_map_for(BoxOs::Win32);
    let connection = mapped_box_connection(MappedBoxConnectionOptions { box_id: "win".to_owned(), paths: Some(paths.clone()), ..Default::default() });
    let exec = connection.inner.exec.borrow().clone();
    connection.inner.exec.replace(Rc::new(move |mut options: BoxExecOptions| {
        // As git.exe does: the index path is the box's own, and an absolute path is printed as `C:/…`.
        if let Some(index) = options.env.as_mut().and_then(|env| env.get_mut("GIT_INDEX_FILE")) {
            *index = box_to_host_path(&paths, index).unwrap_or_else(|| "/nonexistent/index".to_owned());
        }
        if options.args.iter().any(|arg| arg == "--git-common-dir") {
            options.command = "/bin/sh".to_owned();
            options.args.splice(0..0, ["-c", r#"git "$@" | sed "s#^/#C:/orq/#""#, "sh"].map(str::to_owned));
        }
        exec(options)
    }));
    let project = box_project(connection.clone()).await;
    let repo = &project.repo;
    let linked = format!("{}-linked", repo.dir);
    repo.git(&["worktree", "add", "-q", &linked]).await.unwrap();

    for dir in [&repo.dir, &linked] {
        let captured = project.service_at(dir).capture_baseline(baseline_of(dir, dir, 0)).await.unwrap().unwrap();
        assert_eq!(captured.status, CheckpointStatus::Ready, "{:?}", captured.detail);
        assert_eq!(tree_paths(repo, &captured.r#ref).await.unwrap(), ["a.txt"]);
    }
    assert_eq!(index_leftovers(&connection.inner, path::join(&[&repo.dir, ".git"])).await, [""; 0]);
}

/// "an untracked embedded repository of a box project is probed in the box"
#[rt::test]
async fn an_embedded_repository_of_a_box_project_is_probed_in_the_box() {
    let project = box_project(local_box_connection(LocalBoxConnectionOptions::default())).await;
    let repo = &project.repo;
    repo.write("nested/inner.txt", "inner\n").await.unwrap();
    repo.git(&["-C", "nested", "init", "-q", "-b", "main", "."]).await.unwrap();

    let captured = project.service_at(&repo.dir).capture_baseline(baseline_of("t1", &repo.dir, 0)).await.unwrap().unwrap();
    assert_eq!(captured.status, CheckpointStatus::Ready, "{:?}", captured.detail);
    assert_eq!(tree_paths(repo, &captured.r#ref).await.unwrap(), ["a.txt"]);
}

/// "a box that cannot be reached fails the capture and the delete, and a destroyed one lets the thread go"
#[rt::test]
async fn an_unreachable_box_fails_the_capture_and_the_delete() {
    let base = local_box_connection(LocalBoxConnectionOptions::default());
    let project = box_project(base.clone()).await;
    let repo = &project.repo;
    let service = project.service_at(&repo.dir);
    service.capture_baseline(baseline_of("t1", &repo.dir, 0)).await.unwrap();

    base.set_connected(false);
    let baseline = service.capture_baseline(baseline_of("t1", &repo.dir, 1)).await.unwrap().unwrap();
    assert_eq!((baseline.status, baseline.turn_count), (CheckpointStatus::Error, 1));
    let turn_end = CaptureTurnEndInput {
        thread_id: "t1".to_owned(),
        cwd: repo.dir.clone(),
        turn_id: Some("turn-1".to_owned()),
        turn_count: Some(1),
        ..Default::default()
    };
    let summary = service.capture_turn_end(turn_end).await.unwrap().unwrap();
    assert_eq!((summary.status, summary.turn_count), (CheckpointStatus::Error, 1));
    let error = service.delete_thread_refs(refs_input(&repo.dir)).await.unwrap_err();
    assert!(error.message().contains("Box is not connected"), "{error}");

    base.set_connected(true);
    service.delete_thread_refs(refs_input(&repo.dir)).await.unwrap();
    assert_eq!(ref_names(repo, &checkpoint_ref_namespace("t1").unwrap()).await.unwrap(), [""; 0]);

    let unreachable = create_checkpoint_service(CheckpointServiceOptions {
        git_env: repo.git_env.clone(),
        runner_for: Some(Rc::new(|_| Box::pin(async { Err(Error::new("Could not reach the project's box")) }))),
        repository_gone: Some(Rc::new(|cwd| Box::pin(async move { cwd == "/destroyed" }))),
        ..Default::default()
    });
    let baseline = unreachable.capture_baseline(baseline_of("t1", &repo.dir, 0)).await.unwrap().unwrap();
    assert_eq!(baseline.status, CheckpointStatus::Error);
    let error = unreachable.delete_thread_refs(refs_input(&repo.dir)).await.unwrap_err();
    assert!(error.message().contains("Could not reach"), "{error}");
    unreachable.delete_thread_refs(refs_input("/destroyed")).await.unwrap();
}

/// "a box is gone once its record says destroyed or was pruned, never because boxes.json does not read"
#[rt::test]
async fn a_box_is_gone_once_its_record_says_so() {
    let dir = temp_dir("orq-box-gone-");
    let appdir = dir.path();
    assert!(!is_box_gone(appdir, "b1").await);
    let file = boxes_store_path(appdir);
    fs::mkdir(&path::dirname(&file), MkdirOptions::RECURSIVE).await.unwrap();
    fs::write_file(&file, r#"{"boxes":{"b1":{"state":"stopped"},"b2":{"state":"destroyed"}}}"#).await.unwrap();
    assert!(!is_box_gone(appdir, "b1").await);
    assert!(is_box_gone(appdir, "b2").await);
    assert!(is_box_gone(appdir, "b3").await);
    fs::write_file(&file, "{").await.unwrap();
    assert!(!is_box_gone(appdir, "b2").await);
}
