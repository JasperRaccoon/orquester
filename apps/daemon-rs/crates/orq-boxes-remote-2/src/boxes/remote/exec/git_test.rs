//! Port of apps/daemon/src/boxes/remote/exec/git.test.ts
use super::*;
use orq_api_5::api_pkg::{GitFileChange, GitStatusResponse};
use orq_boxes_1::boxes::contracts::BoxExecOptions;
use orq_boxes_client_1::boxes::testing::{BoxSysInfoOverrides, LocalBoxConnection, LocalBoxConnectionOptions, local_box_connection};
use orq_boxes_remote_1::boxes::remote::exec::testing::{FakeBoxes, box_record, fake_boxes};
use orq_config_3::config_pkg::{StoredBox, StoredBoxProject};
use orq_root_3::git::{GitDiffOptions, GitError, GitLogOptions, GitService, GitServiceOptions, GitWatcher, WatchedGit};
use orq_workflows_1::workflows::projects::GitStatusReader;
use rt::Deferred;
use rt::fs::sync;
use rt::process::{ExecFileOptions, ExecOutput, exec_file};
use rt::testing::{TempDir, temp_dir};
use std::cell::{Cell, RefCell};
use std::sync::mpsc;

struct Fixture {
    root: TempDir,
    project: String,
    bare: String,
    box_home: String,
    connection: Rc<LocalBoxConnection>,
    execs: Rc<RefCell<Vec<BoxExecOptions>>>,
    git: Rc<GitService>,
    boxes: FakeBoxes,
}

async fn git(cwd: Option<&str>, env: Option<rt::Env>, args: &[&str]) -> String {
    exec_file("git", args, ExecFileOptions { cwd: cwd.map(str::to_owned), env, ..Default::default() }).await.unwrap().stdout
}

/// The record of `box-1`, whose project is at `path`.
fn project_box(path: &str) -> StoredBox {
    box_record("box-1", |record| {
        record.project = Some(Some(StoredBoxProject { workspace: "ws".into(), name: "app".into(), path: path.into(), ..Default::default() }));
    })
}

/// A "box" project: a repo with one commit and an `origin` bare remote. The box user's HOME holds the identity (as the box setup writes
/// it), and the host process env has none: a commit that succeeds proves git ran with the box's HOME.
async fn fixture() -> Fixture {
    let root = temp_dir("orq-box-git-");
    let (project, bare, box_home) = (root.join("ws/app"), root.join("origin.git"), root.join("box-home"));
    sync::mkdir(&project, rt::fs::MkdirOptions::RECURSIVE).unwrap();
    root.write("box-home/.gitconfig", "[user]\n\tname = Box User\n\temail = box@example.com\n[commit]\n\tgpgsign = false\n[init]\n\tdefaultBranch = main\n");
    let mut env = rt::env::all();
    env.insert("HOME".into(), box_home.clone());
    env.insert("GIT_CONFIG_NOSYSTEM".into(), "1".into());
    git(None, Some(env.clone()), &["init", "-q", "--bare", "-b", "main", &bare]).await;
    git(Some(&project), Some(env.clone()), &["init", "-q", "-b", "main"]).await;
    root.write("ws/app/kept.txt", "one\n");
    for args in [&["add", "-A"][..], &["commit", "-qm", "root"], &["remote", "add", "origin", &bare], &["push", "-q", "-u", "origin", "main"]] {
        git(Some(&project), Some(env.clone()), args).await;
    }

    let connection = local_box_connection(LocalBoxConnectionOptions {
        box_id: Some("box-1".into()),
        sys: BoxSysInfoOverrides { home: Some(box_home.clone()), ..Default::default() },
        ..Default::default()
    });
    let execs: Rc<RefCell<Vec<BoxExecOptions>>> = Rc::default();
    let (recorded, local_exec) = (execs.clone(), connection.exec.borrow().clone());
    connection.exec.replace(Rc::new(move |options| {
        recorded.borrow_mut().push(options.clone());
        local_exec(options)
    }));
    let boxes = fake_boxes();
    boxes.add(project_box(&project), Some(connection.clone()));
    let service = GitService::with_options(GitServiceOptions {
        // The host runner must never be used for the box project.
        runner: Some(Rc::new(|_, _, _| Box::pin(async { Err(Error::new("host git ran for a box project")) }))),
        route: Some(create_box_git_route_resolver(boxes.registry.clone())),
    });
    Fixture { root, project, bare, box_home, connection, execs, git: service, boxes }
}

/// "status, diff, stage, commit, log and push run in the box with the box's HOME and git auth env"
#[rt::test]
async fn status_diff_stage_commit_log_and_push_run_in_the_box() {
    let f = fixture().await;
    let in_git = |name: &str| format!("{}/.git/{name}", f.project);
    let (monitor, monitor_ran, hook_ran) = (in_git("fsmonitor"), in_git("fsmonitor-ran"), in_git("hook-ran"));
    let executable = || rt::fs::WriteFileOptions::new().mode(0o755);
    sync::write_file_with(&monitor, "#!/bin/sh\nprintf invoked > .git/fsmonitor-ran\n", executable()).unwrap();
    sync::write_file_with(&in_git("hooks/pre-commit"), "#!/bin/sh\nprintf invoked > .git/hook-ran\n", executable()).unwrap();
    git(Some(&f.project), None, &["config", "core.fsmonitor", &monitor]).await;
    // A native positive control proves this repository's monitor really would execute.
    git(Some(&f.project), None, &["status", "--porcelain"]).await;
    assert_eq!(sync::read_file_to_string(&monitor_ran).unwrap(), "invoked");
    sync::rm(&monitor_ran, rt::fs::RmOptions::new()).unwrap();
    f.root.write("ws/app/kept.txt", "one\ntwo\n");
    f.root.write("ws/app/new.txt", "fresh\n");

    let status = f.git.status(&f.project).await.unwrap();
    assert!(status.is_repo);
    assert_eq!(status.branch.as_deref(), Some("main"));
    assert_eq!(status.upstream.as_deref(), Some("origin/main"));
    let mut files: Vec<(&str, &str)> = status.files.iter().map(|file| (file.path.as_str(), file.status.as_str())).collect();
    files.sort_unstable();
    assert_eq!(files, [("kept.txt", "modified"), ("new.txt", "untracked")]);

    let modified = f.git.diff(&f.project, "kept.txt", GitDiffOptions::default()).await.unwrap();
    assert!(modified.diff.lines().any(|line| line == "+two"));
    // An untracked file's synthesized patch is read through the box's file channel.
    let untracked = f.git.diff(&f.project, "new.txt", GitDiffOptions::default()).await.unwrap();
    assert!(untracked.diff.contains("new file mode 100644"));
    assert!(untracked.diff.lines().any(|line| line == "+fresh"));
    assert!(f.connection.calls.borrow().iter().any(|call| call.method == "fs.realpath"));

    f.git.stage(&f.project, &[]).await.unwrap();
    assert!(f.git.commit(&f.project, "box commit", Some("made in the box")).await.unwrap().ok);
    let log = f.git.log(&f.project, GitLogOptions { limit: Some(5.0), ..Default::default() }).await.unwrap();
    assert_eq!(log[0].subject, "box commit");
    assert_eq!(log[0].author_name, "Box User");
    assert_eq!(log.len(), 2);

    assert!(f.git.push(&f.project).await.unwrap().ok);
    assert_eq!(git(Some(&f.bare), None, &["rev-parse", "main"]).await.trim(), log[0].sha);

    assert!(f.git.fetch(&f.project).await.unwrap().ok);
    // FETCH_HEAD's mtime comes from the box's fs.stat.
    assert!(f.git.status(&f.project).await.unwrap().last_fetched.is_some_and(|at| !at.is_empty()));

    // Every git ran through the box connection, in the project dir, with the box env only.
    let git_execs: Vec<BoxExecOptions> = f.execs.borrow().iter().filter(|exec| exec.command == "git").cloned().collect();
    assert!(git_execs.len() > 5);
    let env = |exec: &BoxExecOptions, name: &str| exec.env.as_ref().and_then(|env| env.get(name).cloned());
    for exec in &git_execs {
        assert_eq!(exec.cwd.as_deref(), Some(f.project.as_str()));
        assert_eq!(env(exec, "HOME").as_deref(), Some(f.box_home.as_str()));
        // No credential helper (a box never gets a token) and no GIT_SSH_COMMAND over the box's pinned config.
        assert_eq!(env(exec, "GIT_CONFIG_COUNT"), None);
        assert_eq!(env(exec, "GIT_SSH_COMMAND"), None);
        assert_eq!(env(exec, "PATH"), None, "the host env is never passed");
    }
    // Reading a box repo never executes its monitor; a deliberate commit keeps its own hook.
    assert_eq!(sync::read_file(&monitor_ran).unwrap_err().code(), Some("ENOENT"));
    assert_eq!(sync::read_file_to_string(&hook_ran).unwrap(), "invoked");
    let push = git_execs.iter().find(|exec| exec.args.get(2).is_some_and(|arg| arg == "push")).unwrap();
    assert_eq!(env(push, "GIT_TERMINAL_PROMPT").as_deref(), Some("0"));
}

/// "an untracked symlink is rendered from its target, read in the box"
#[rt::test]
async fn an_untracked_symlink_is_rendered_from_its_target_read_in_the_box() {
    let f = fixture().await;
    sync::symlink("/etc/hostname", &f.root.join("ws/app/link")).unwrap();
    let diff = f.git.diff(&f.project, "link", GitDiffOptions::default()).await.unwrap().diff;
    assert!(diff.contains("new file mode 120000"));
    assert!(diff.lines().any(|line| line == "+/etc/hostname"));
    assert!(f.execs.borrow().iter().any(|exec| exec.command == "readlink"));
}

/// "a box that is not connected is a 409 BOX_NOT_READY GitError; host projects keep the host runner"
#[rt::test]
async fn a_box_that_is_not_connected_is_a_409_and_host_projects_keep_the_host_runner() {
    let connection = local_box_connection(LocalBoxConnectionOptions { box_id: Some("box-1".into()), ..Default::default() });
    connection.set_connected(false);
    let boxes = fake_boxes();
    boxes.add(project_box("/ws/app"), Some(connection));
    let host_calls: Rc<RefCell<Vec<Vec<String>>>> = Rc::default();
    let calls = host_calls.clone();
    let git = GitService::with_options(GitServiceOptions {
        runner: Some(Rc::new(move |_, args, _| {
            calls.borrow_mut().push(args);
            Box::pin(async { Ok(ExecOutput { stdout: "true\n".into(), stderr: String::new() }) })
        })),
        route: Some(create_box_git_route_resolver(boxes.registry.clone())),
    });
    let error = git.status("/ws/app").await.unwrap_err();
    let error = error.downcast_ref::<GitError>().unwrap();
    assert_eq!((error.status, error.code.as_deref()), (409, Some("BOX_NOT_READY")));

    assert!(git.is_repo("/elsewhere").await.unwrap());
    assert_eq!(*host_calls.borrow(), [["-c", "core.fsmonitor=false", "-c", "core.hooksPath=/dev/null", "rev-parse", "--is-inside-work-tree"]]);
}

/// Keeps a paused clock where it is until dropped: it does not run ahead while a blocking task does.
fn hold_clock() -> mpsc::Sender<()> {
    let (hold, held) = mpsc::channel();
    rt::spawn(async move { _ = rt::runtime::blocking(move || Ok(held.recv().is_err())).await }).detach();
    hold
}

/// Changes the tree right after the first (baseline) read.
struct Counting {
    git: Rc<GitService>,
    polls: Cell<u32>,
    file: String,
}
#[async_trait(?Send)]
impl GitStatusReader for Counting {
    async fn status(&self, cwd: &str) -> Result<GitStatusResponse> {
        let _hold = hold_clock();
        self.polls.set(self.polls.get() + 1);
        let status = self.git.status(cwd).await?;
        if self.polls.get() == 1 {
            sync::write_file(&self.file, "x\n")?;
        }
        Ok(status)
    }
}

#[async_trait(?Send)]
impl WatchedGit for Counting {
    async fn content_stamp(&self, cwd: &str, files: &[GitFileChange]) -> Result<String> {
        self.git.content_stamp(cwd, files).await
    }
}

/// "the watcher's polling reads status in the box and announces a change". The clock is held while git works, so that git's own
/// timeouts do not run out, and jumps the interval between two reads.
#[rt::test(paused)]
async fn the_watchers_polling_reads_status_in_the_box_and_announces_a_change() {
    let hold = hold_clock();
    let f = fixture().await;
    drop(hold);
    let changed: Deferred<GitStatusResponse> = Deferred::new();
    let counting = GitService::with_options(GitServiceOptions { route: Some(create_box_git_route_resolver(f.boxes.registry.clone())), ..Default::default() });
    let reader = Counting { git: counting, polls: Cell::new(0), file: f.root.join("ws/app/later.txt") };
    let announced = changed.clone();
    let watcher = GitWatcher::new(Rc::new(reader), Rc::new(move |_, status| _ = announced.resolve(status.clone())));
    watcher.subscribe(&f.project);
    let status = changed.promise().await;
    watcher.stop();
    assert!(status.files.iter().any(|file| file.path == "later.txt"));
    assert!(f.execs.borrow().iter().any(|exec| exec.command == "git" && exec.args.iter().any(|arg| arg == "status")));
}
