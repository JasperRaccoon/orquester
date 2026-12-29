//! Port of apps/daemon/src/agent-host/checkpoints/service.test.ts
//!
//! Checkpoint service tests against REAL temporary git repositories.
//!
//! Every assertion here is about what git actually did: the captured tree, the refs that exist, and, above all, what the user's repository looks
//! like afterwards (nothing touches the index, HEAD, a branch, the stash or the visible reflog).
use super::*;
use crate::agent_host::checkpoints::test_support::{TempRepo, create_temp_repo, ref_names, snapshot_user_git_state, tree_paths};
use rt::fs::{self, RmOptions};
use rt::testing::temp_dir;
use rt::{Deferred, path};
use std::cell::Cell;
use std::ops::Deref;

const THREAD: &str = "thread-alpha";

/// A [`TempRepo`] removed after the test, whatever its outcome.
struct Repo(TempRepo);
impl Deref for Repo {
    type Target = TempRepo;
    fn deref(&self) -> &TempRepo {
        &self.0
    }
}
impl Drop for Repo {
    fn drop(&mut self) {
        let _ = fs::sync::rm(&path::dirname(&self.0.dir), RmOptions::RECURSIVE_FORCE);
    }
}
impl Repo {
    async fn put(&self, relative: &str, contents: &str) {
        self.write(relative, contents).await.unwrap();
    }
    async fn run(&self, args: &[&str]) -> String {
        self.git(args).await.unwrap()
    }
    async fn read(&self, args: &[&str]) -> String {
        self.git_read_only(args).await.unwrap()
    }
    async fn refs(&self, pattern: &str) -> Vec<String> {
        ref_names(self, pattern).await.unwrap()
    }
    async fn thread_refs(&self, thread_id: &str) -> Vec<String> {
        self.refs(&namespace(thread_id)).await
    }
    async fn tree(&self, name: &str) -> Vec<String> {
        tree_paths(self, name).await.unwrap()
    }
    /// Plant refs at HEAD in one git process.
    async fn plant(&self, refs: &[String]) {
        let head = self.read(&["rev-parse", "HEAD"]).await;
        let commands: String = refs.iter().map(|name| format!("create {name}\0{}\0", head.trim())).collect();
        self.git_stdin(&commands, &["update-ref", "-z", "--stdin"]).await.unwrap();
    }
}

async fn temp_repo() -> Repo {
    Repo(create_temp_repo().await.unwrap())
}

/// A repo with one commit, a staged file, an untracked file and an ignored file.
async fn seeded_repo() -> Repo {
    let repo = temp_repo().await;
    repo.put(".gitignore", "ignored.log\n").await;
    repo.put("tracked.txt", "one\n").await;
    repo.run(&["add", ".gitignore", "tracked.txt"]).await;
    repo.run(&["commit", "-qm", "initial"]).await;
    repo.put("staged.txt", "staged\n").await;
    repo.run(&["add", "staged.txt"]).await;
    repo.put("untracked.txt", "untracked\n").await;
    repo.put("ignored.log", "noise\n").await;
    repo
}

/// A repo whose only commit has `a.txt` with `contents`.
async fn repo_with_a(contents: &str) -> Repo {
    let repo = temp_repo().await;
    repo.put("a.txt", contents).await;
    repo.run(&["add", "a.txt"]).await;
    repo.run(&["commit", "-qm", "initial"]).await;
    repo
}

fn service_with(git_env: Env) -> Rc<dyn CheckpointService> {
    create_checkpoint_service(CheckpointServiceOptions { git_env, ..Default::default() })
}
fn service_for(repo: &Repo) -> Rc<dyn CheckpointService> {
    service_with(repo.git_env.clone())
}
fn path_env() -> Env {
    Env::from([("PATH".to_owned(), rt::process::env_var("PATH").unwrap_or_else(|| "/usr/bin:/bin".to_owned()))])
}

fn turn_ref(thread_id: &str, turn_count: i64) -> String {
    checkpoint_ref_for_thread_turn(thread_id, turn_count).unwrap()
}
fn turn_refs(turn_counts: &[i64]) -> Vec<String> {
    turn_counts.iter().map(|turn_count| turn_ref(THREAD, *turn_count)).collect()
}
fn namespace(thread_id: &str) -> String {
    checkpoint_ref_namespace(thread_id).unwrap()
}

fn baseline(cwd: &str) -> CaptureBaselineInput {
    CaptureBaselineInput { thread_id: THREAD.to_owned(), cwd: cwd.to_owned(), ..Default::default() }
}
fn baseline_of(cwd: &str, turn_id: &str) -> CaptureBaselineInput {
    CaptureBaselineInput { turn_id: Some(turn_id.to_owned()), ..baseline(cwd) }
}
fn turn_end(cwd: &str, turn_id: &str) -> CaptureTurnEndInput {
    CaptureTurnEndInput { thread_id: THREAD.to_owned(), cwd: cwd.to_owned(), turn_id: Some(turn_id.to_owned()), ..Default::default() }
}
fn diff_of(cwd: &str, from_turn_count: i64, to_turn_count: i64) -> ReadTurnDiffInput {
    ReadTurnDiffInput { thread_id: THREAD.to_owned(), cwd: cwd.to_owned(), from_turn_count, to_turn_count, ignore_whitespace: None }
}
fn prune_to(cwd: &str, target_turn_count: i64) -> PruneAboveInput {
    PruneAboveInput { thread_id: THREAD.to_owned(), cwd: cwd.to_owned(), target_turn_count, dropped_turn_counts: None }
}

fn paths(files: &[CheckpointFile]) -> Vec<&str> {
    let mut paths: Vec<&str> = files.iter().map(|file| file.path.as_str()).collect();
    paths.sort();
    paths
}

/// A fold row of `turn_id`.
fn row(turn_id: &str, turn_count: i64, name: &str, status: CheckpointStatus, message: &str) -> Checkpoint {
    Checkpoint {
        turn_id: Some(turn_id.to_owned()),
        checkpoint_turn_count: turn_count,
        checkpoint_ref: name.to_owned(),
        status,
        files: vec![],
        assistant_message_id: Some(message.to_owned()),
        completed_at: rt::date::iso(0),
        origin: rt::Origin::new(),
    }
}

/// captures tracked, staged and untracked files and never an ignored one
#[rt::test]
async fn captures_tracked_staged_and_untracked_never_ignored() {
    let repo = seeded_repo().await;
    let result = service_for(&repo).capture_baseline(baseline(&repo.dir)).await.unwrap().expect("a git project captures a baseline");

    assert_eq!(result, CaptureResult { turn_count: 0, r#ref: turn_ref(THREAD, 0), status: CheckpointStatus::Ready, detail: None });
    assert_eq!(repo.tree(&result.r#ref).await, [".gitignore", "staged.txt", "tracked.txt", "untracked.txt"]);
}

/// the user's index, HEAD, refs, stash and reflog are byte-identical afterwards
#[rt::test]
async fn the_users_git_state_is_byte_identical_afterwards() {
    let repo = seeded_repo().await;

    // A stash and a second branch, so there is something to destroy.
    repo.put("tracked.txt", "one\ntwo\n").await;
    repo.run(&["stash", "push", "-q", "-m", "user stash"]).await;
    repo.run(&["branch", "feature"]).await;

    let before = snapshot_user_git_state(&repo).await.unwrap();
    let service = service_for(&repo);
    service.capture_baseline(baseline(&repo.dir)).await.unwrap();
    let end = CaptureTurnEndInput { assistant_message_id: Some("msg-1".to_owned()), ..turn_end(&repo.dir, "turn-1") };
    service.capture_turn_end(end).await.unwrap();
    let after = snapshot_user_git_state(&repo).await.unwrap();

    assert_eq!(after.index_sha, before.index_sha, "the user's index was not rewritten");
    assert_eq!(after.head, before.head);
    assert_eq!(after.stashes, before.stashes);
    assert_eq!(after.status, before.status);
    assert_eq!(after.head_reflog, before.head_reflog);
    let lines = |text: &str| text.split('\n').filter(|line| !line.is_empty()).map(str::to_owned).collect::<Vec<_>>();
    let user_refs: Vec<String> = lines(&after.branches).into_iter().filter(|line| !line.starts_with("refs/orquester/checkpoints/")).collect();
    assert_eq!(user_refs, before.branches.trim_end().split('\n').collect::<Vec<_>>());
    // The only new refs are ours.
    let new_refs: Vec<String> = lines(&after.branches).into_iter().filter(|line| !before.branches.contains(line)).collect();
    assert!(!new_refs.is_empty());
    for line in new_refs {
        assert!(line.starts_with(&namespace(THREAD)), "unexpected new ref: {line}");
    }
    // …and the checkpoint namespace has no reflog of its own.
    let logs = repo.git_read_only(&["reflog", "show", &turn_ref(THREAD, 0)]).await.unwrap_or_default();
    assert_eq!(logs.trim(), "");
}

/// turn end diffs against the baseline and reports the changed files
#[rt::test]
async fn turn_end_diffs_against_the_baseline() {
    let repo = seeded_repo().await;
    let service = service_for(&repo);

    service.capture_baseline(baseline(&repo.dir)).await.unwrap();
    repo.put("tracked.txt", "one\ntwo\nthree\n").await;
    repo.put("created.txt", "new\n").await;
    fs::rm(&path::join(&[&repo.dir, "untracked.txt"]), RmOptions::new()).await.unwrap();

    let end = CaptureTurnEndInput { assistant_message_id: Some("msg-1".to_owned()), ..turn_end(&repo.dir, "turn-1") };
    let summary = service.capture_turn_end(end).await.unwrap().unwrap();

    assert_eq!((summary.turn_count, summary.status), (1, CheckpointStatus::Ready));
    assert_eq!(summary.turn_id.as_deref(), Some("turn-1"));
    assert_eq!(summary.assistant_message_id.as_deref(), Some("msg-1"));
    assert_eq!(summary.detail, None);
    assert!(rt::date::parse(&summary.completed_at) > 0.0);
    assert_eq!(paths(&summary.files), ["created.txt", "tracked.txt", "untracked.txt"]);
    let counts = |path: &str| summary.files.iter().find(|file| file.path == path).map(|file| (file.additions, file.deletions));
    assert_eq!(counts("tracked.txt"), Some((2, 0)));
    assert_eq!(counts("untracked.txt"), Some((0, 1)));
}

/// a placeholder checkpoint is reused at its own turn count
#[rt::test]
async fn a_placeholder_is_reused_at_its_own_turn_count() {
    let repo = seeded_repo().await;
    let service = service_for(&repo);
    service.capture_baseline(baseline(&repo.dir)).await.unwrap();

    let placeholder = row("turn-1", 1, &turn_ref(THREAD, 1), CheckpointStatus::Missing, "msg-placeholder");
    repo.put("tracked.txt", "one\ntwo\n").await;
    let end = CaptureTurnEndInput { checkpoints: Some(Rc::new(vec![placeholder])), ..turn_end(&repo.dir, "turn-1") };
    let summary = service.capture_turn_end(end).await.unwrap().unwrap();

    assert_eq!(summary.turn_count, 1, "reused, not incremented past");
    assert_eq!(summary.assistant_message_id.as_deref(), Some("msg-placeholder"));
    assert_eq!(paths(&summary.files), ["tracked.txt"]);
}

/// a turn that already has a real checkpoint is skipped
#[rt::test]
async fn a_turn_with_a_real_checkpoint_is_skipped() {
    let repo = seeded_repo().await;
    let service = service_for(&repo);
    service.capture_baseline(baseline(&repo.dir)).await.unwrap();

    let captured = row("turn-1", 1, &turn_ref(THREAD, 1), CheckpointStatus::Ready, "msg-1");
    let end = CaptureTurnEndInput { checkpoints: Some(Rc::new(vec![captured])), ..turn_end(&repo.dir, "turn-1") };
    assert_eq!(service.capture_turn_end(end).await.unwrap(), None);
    assert_eq!(repo.thread_refs(THREAD).await, turn_refs(&[0]));
}

/// only the session's active turn produces a completion checkpoint
#[rt::test]
async fn only_the_active_turn_produces_a_checkpoint() {
    let repo = seeded_repo().await;
    let service = service_for(&repo);
    service.capture_baseline(baseline(&repo.dir)).await.unwrap();

    let end = |turn_id: &str| CaptureTurnEndInput { active_turn_id: Some("turn-new".to_owned()), ..turn_end(&repo.dir, turn_id) };
    assert_eq!(service.capture_turn_end(end("turn-old")).await.unwrap(), None);
    assert_eq!(service.capture_turn_end(end("turn-new")).await.unwrap().unwrap().turn_count, 1);
}

/// readTurnDiff: equal turns short-circuit without touching git
#[rt::test]
async fn read_turn_diff_equal_turns_short_circuit() {
    let service = service_with(path_env());
    assert_eq!(service.read_turn_diff(diff_of("/nonexistent-path-for-a-short-circuit", 3, 3)).await.unwrap(), "");
}

/// readTurnDiff shows whitespace changes by default and can be told to hide them
#[rt::test]
async fn read_turn_diff_whitespace() {
    let repo = repo_with_a("alpha\nbeta\n").await;
    let service = service_for(&repo);
    service.capture_baseline(baseline(&repo.dir)).await.unwrap();
    repo.put("a.txt", "alpha   \nbeta\n").await;
    service.capture_turn_end(turn_end(&repo.dir, "turn-1")).await.unwrap();

    let exact = service.read_turn_diff(diff_of(&repo.dir, 0, 1)).await.unwrap();
    assert!(rt::re!(r"^diff --git a\/a\.txt b\/a\.txt$", "m").test(&exact), "{exact}");
    assert!(rt::re!(r"^\+alpha {3}$", "m").test(&exact), "a whitespace-only change shows by default");

    let ignored = service.read_turn_diff(ReadTurnDiffInput { ignore_whitespace: Some(true), ..diff_of(&repo.dir, 0, 1) }).await.unwrap();
    assert_eq!(ignored, "", "hidden when asked");

    // Each flag is its own cache entry: the default read is still whole.
    assert_eq!(service.read_turn_diff(diff_of(&repo.dir, 0, 1)).await.unwrap(), exact);
}

/// readTurnDiff carries a binary file as git's one-line marker beside the text files
#[rt::test]
async fn read_turn_diff_binary_marker() {
    let repo = repo_with_a("alpha\n").await;
    let service = service_for(&repo);
    service.capture_baseline(baseline(&repo.dir)).await.unwrap();
    // 64 KiB with NUL bytes: git's own binary test, and big enough that a binary patch would dwarf the marker.
    repo.put("logo.png", &"\u{89}PNG\0\u{1}".repeat(10_000)).await;
    repo.put("a.txt", "alpha\nbeta\n").await;
    service.capture_turn_end(turn_end(&repo.dir, "turn-1")).await.unwrap();

    let diff = service.read_turn_diff(diff_of(&repo.dir, 0, 1)).await.unwrap();
    assert!(rt::re!(r"^diff --git a\/logo\.png b\/logo\.png$", "m").test(&diff));
    assert!(rt::re!(r"^Binary files \/dev\/null and b\/logo\.png differ$", "m").test(&diff));
    assert!(!diff.contains("GIT binary patch"));
    assert!(rt::re!(r"^\+beta$", "m").test(&diff), "the text file beside it keeps its hunk");
    assert!(diff.len() < 1_000, "{} bytes", diff.len());
}

/// captures prune to the 200-ref cap, oldest first
#[rt::test]
async fn captures_prune_to_the_cap_oldest_first() {
    let repo = seeded_repo().await;
    let service = service_for(&repo);

    // Plant 200 refs in one git process, then capture one more.
    repo.plant(&turn_refs(&(0..200).collect::<Vec<_>>())).await;
    let summary = service.capture_turn_end(turn_end(&repo.dir, "turn-200")).await.unwrap().unwrap();

    assert_eq!(summary.turn_count, 200);
    let refs = repo.thread_refs(THREAD).await;
    assert_eq!(refs.len(), 200);
    assert!(!refs.contains(&turn_ref(THREAD, 0)), "the oldest ref was pruned");
    assert!(refs.contains(&turn_ref(THREAD, 1)));
    assert!(refs.contains(&turn_ref(THREAD, 200)));
}

/// pruneAbove deletes every ref above the target and nothing else
#[rt::test]
async fn prune_above_deletes_only_above_the_target() {
    let repo = seeded_repo().await;
    let service = service_for(&repo);
    let other = turn_ref("other-thread", 0);
    repo.plant(&[turn_refs(&[0, 1, 2, 3]), vec![other.clone()]].concat()).await;

    service.prune_above(prune_to(&repo.dir, 1)).await.unwrap();

    assert_eq!(repo.thread_refs(THREAD).await, turn_refs(&[0, 1]));
    assert_eq!(repo.thread_refs("other-thread").await, [other]);
    assert_eq!(repo.refs("refs/heads/").await, ["refs/heads/main"]);
}

/// deleteThreadRefs removes every ref under the thread's prefix and nothing else
#[rt::test]
async fn delete_thread_refs_removes_the_threads_prefix() {
    let repo = seeded_repo().await;
    let service = service_for(&repo);
    let other = turn_ref("other-thread", 0);
    repo.plant(&[turn_refs(&[0, 1]), vec![other.clone(), format!("{}/stray", namespace(THREAD))]].concat()).await;

    service.delete_thread_refs(DeleteThreadRefsInput { thread_id: THREAD.to_owned(), cwd: repo.dir.clone() }).await.unwrap();

    assert_eq!(repo.thread_refs(THREAD).await, [""; 0]);
    assert_eq!(repo.thread_refs("other-thread").await, [other]);
    assert_eq!(repo.refs("refs/heads/").await, ["refs/heads/main"]);
}

/// a non-git directory is a silent no-op on every path
#[rt::test]
async fn a_non_git_directory_is_a_silent_no_op() {
    let dir = temp_dir("orq-ckpt-plain-");
    let mut git_env = path_env();
    git_env.insert("HOME".to_owned(), dir.path().to_owned());
    let service = service_with(git_env);

    let none = service.capture_baseline(baseline(dir.path())).await.unwrap();
    assert_eq!(none, None, "null is reserved for a project with no checkpoints at all");
    assert_eq!(service.capture_turn_end(turn_end(dir.path(), "turn-1")).await.unwrap(), None);
    service.prune_above(prune_to(dir.path(), 0)).await.unwrap();
    service.delete_thread_refs(DeleteThreadRefsInput { thread_id: THREAD.to_owned(), cwd: dir.path().to_owned() }).await.unwrap();
    assert!(service.read_turn_diff(diff_of(dir.path(), 0, 1)).await.unwrap_err().is::<CheckpointTurnRangeError>());
    // A directory that does not exist at all behaves the same way.
    assert_eq!(service.capture_baseline(baseline(&dir.join("gone"))).await.unwrap(), None);
}

/// an untracked embedded repository does not break capture
#[rt::test]
async fn an_untracked_embedded_repository_does_not_break_capture() {
    let repo = seeded_repo().await;

    // A nested repository with no commit: `git add -A` refuses to stage it.
    let nested = path::join(&[&repo.dir, "nested"]);
    repo.put("nested/inner.txt", "inner\n").await;
    repo.run(&["-C", &nested, "init", "-q", "-b", "main", "."]).await;

    let result = service_for(&repo).capture_baseline(baseline(&repo.dir)).await.unwrap().unwrap();
    assert_eq!(result.status, CheckpointStatus::Ready, "the capture recovered by excluding the embedded repo: {:?}", result.detail);
    let paths = repo.tree(&result.r#ref).await;
    assert!(paths.contains(&"tracked.txt".to_owned()));
    assert!(!paths.iter().any(|entry| entry.starts_with("nested/")), "nested was staged: {paths:?}");
}

/// a cone sparse checkout captures skipped files instead of deleting them
#[rt::test]
async fn a_cone_sparse_checkout_captures_skipped_files() {
    let repo = temp_repo().await;
    repo.put("kept/a.txt", "a\n").await;
    repo.put("skipped/b.txt", "b\n").await;
    repo.put("root.txt", "root\n").await;
    repo.run(&["add", "."]).await;
    repo.run(&["commit", "-qm", "initial"]).await;
    repo.run(&["sparse-checkout", "init", "--cone"]).await;
    repo.run(&["sparse-checkout", "set", "kept"]).await;

    let result = service_for(&repo).capture_baseline(baseline(&repo.dir)).await.unwrap().unwrap();
    assert_eq!(result.status, CheckpointStatus::Ready, "{:?}", result.detail);
    assert_eq!(repo.tree(&result.r#ref).await, ["kept/a.txt", "root.txt", "skipped/b.txt"]);
}

/// Parks the first `write-tree` until released.
struct ParkingRunner {
    inner: Rc<dyn GitRunner>,
    first_write: Cell<bool>,
    parked: Deferred<()>,
    release: Deferred<()>,
}
#[async_trait(?Send)]
impl GitRunner for ParkingRunner {
    async fn run(&self, input: GitRunInput) -> Result<GitRunResult> {
        if self.first_write.get() && input.args.iter().any(|arg| arg == "write-tree") {
            self.first_write.set(false);
            self.parked.resolve(());
            self.release.promise().await;
        }
        self.inner.run(input).await
    }
}

/// concurrent captures on two threads of one repo do not corrupt each other
#[rt::test]
async fn concurrent_captures_do_not_corrupt_each_other() {
    let repo = seeded_repo().await;
    let runner = Rc::new(ParkingRunner {
        inner: create_git_runner(GitRunnerOptions { git_env: repo.git_env.clone(), ..Default::default() }),
        first_write: Cell::new(true),
        parked: Deferred::new(),
        release: Deferred::new(),
    });
    let picked: Rc<dyn GitRunner> = runner.clone();
    let service = create_checkpoint_service(CheckpointServiceOptions {
        git_env: repo.git_env.clone(),
        runner_for: Some(Rc::new(move |_| {
            let picked = picked.clone();
            Box::pin(async move { Ok(Some(picked)) })
        })),
        ..Default::default()
    });
    let of = |thread_id: &str| CaptureBaselineInput { thread_id: thread_id.to_owned(), ..baseline(&repo.dir) };
    let first_pending = service.capture_baseline(of("thread-one"));
    runner.parked.promise().await;
    repo.put("tracked.txt", "two\n").await;
    let second = service.capture_baseline(of("thread-two")).await.unwrap().unwrap();
    runner.release.resolve(());
    let first = first_pending.await.unwrap().unwrap();

    assert_eq!((first.status, second.status), (CheckpointStatus::Ready, CheckpointStatus::Ready));
    let expected = [".gitignore", "staged.txt", "tracked.txt", "untracked.txt"];
    assert_eq!(repo.tree(&first.r#ref).await, expected);
    assert_eq!(repo.tree(&second.r#ref).await, expected);
    assert_eq!(repo.read(&["show", &format!("{}:tracked.txt", first.r#ref)]).await, "one\n");
    assert_eq!(repo.read(&["show", &format!("{}:tracked.txt", second.r#ref)]).await, "two\n");
}

/// a repository with no commits at all still captures a baseline
#[rt::test]
async fn a_repository_with_no_commits_still_captures() {
    let repo = temp_repo().await;
    repo.put("first.txt", "hello\n").await;

    let result = service_for(&repo).capture_baseline(baseline(&repo.dir)).await.unwrap().unwrap();
    assert_eq!(result.status, CheckpointStatus::Ready);
    assert_eq!(repo.tree(&result.r#ref).await, ["first.txt"]);
    // Still no branch, and still no commit on the user's side.
    assert_eq!(repo.refs("refs/heads/").await, [""; 0]);
}

/// a capture failure is reported with a redacted detail, never thrown into the turn
#[rt::test]
async fn a_capture_failure_is_reported_redacted() {
    let repo = seeded_repo().await;
    let home = path::dirname(&repo.dir);
    let mut git_env = repo.git_env.clone();
    git_env.insert("HOME".to_owned(), home.clone());
    let service = service_with(git_env);

    // A real hook refuses the ref and prints its absolute cwd, so the failure exercises both error reporting and home redaction even when run
    // as root.
    let hook = ".git/hooks/reference-transaction";
    repo.put(hook, "#!/bin/sh\npwd >&2\nexit 1\n").await;
    fs::chmod(&path::join(&[&repo.dir, hook]), 0o755).await.unwrap();
    let result = service.capture_baseline(baseline(&repo.dir)).await.unwrap().expect("a git project still reports a result");

    assert_eq!(result.status, CheckpointStatus::Error);
    let detail = result.detail.unwrap();
    assert!(detail.contains('~'), "the failure detail names the redacted path: {detail}");
    assert!(!detail.contains(&home), "the host's home never reaches a timeline row: {detail}");

    let summary = service.capture_turn_end(turn_end(&repo.dir, "turn-1")).await.unwrap().unwrap();
    assert_eq!(summary.status, CheckpointStatus::Error);
    assert_eq!(summary.files, []);
    assert_eq!(summary.turn_id.as_deref(), Some("turn-1"));
}

/// assertRollbackSupported refuses adapters without conversation rewind
#[rt::test]
async fn assert_rollback_supported_refuses_without_rewind() {
    let service = service_with(path_env());
    for adapter in [AgentAdapterId::Grok, AgentAdapterId::Antigravity] {
        assert!(service.assert_rollback_supported(adapter).unwrap_err().is::<CheckpointRollbackUnsupportedError>());
    }
    for adapter in [AgentAdapterId::Claude, AgentAdapterId::Codex, AgentAdapterId::Opencode] {
        service.assert_rollback_supported(adapter).unwrap();
    }
}

/// a turn whose baseline is missing diffs against HEAD, not 404
#[rt::test]
async fn r5_10_a_missing_baseline_diffs_against_head() {
    let repo = seeded_repo().await;
    let service = service_for(&repo);

    // No baseline at all: git was "initialised during the turn".
    repo.put("tracked.txt", "one\nsecond line\n").await;
    let summary = service.capture_turn_end(turn_end(&repo.dir, "turn-1")).await.unwrap().unwrap();
    assert_eq!((summary.turn_count, summary.status), (1, CheckpointStatus::Ready));
    assert_eq!(summary.files, []);
    assert_eq!(repo.thread_refs(THREAD).await, turn_refs(&[1]));

    let diff = service.read_turn_diff(diff_of(&repo.dir, 0, 1)).await.unwrap();
    assert!(diff.contains("tracked.txt"), "the HEAD fallback produced a real patch");
    assert!(rt::re!(r"^\+second line$", "m").test(&diff));

    // A turn ABOVE the highest checkpoint is still a 404: that is the one case it is for.
    let error = service.read_turn_diff(diff_of(&repo.dir, 1, 2)).await.unwrap_err();
    assert_eq!(error.downcast_ref::<CheckpointTurnRangeError>(), Some(&CheckpointTurnRangeError::new(2, 1)));
}

/// with no HEAD at all the fallback is the empty tree
#[rt::test]
async fn r5_10_with_no_head_the_fallback_is_the_empty_tree() {
    let repo = temp_repo().await;
    repo.put("only.txt", "hello\n").await;
    let service = service_for(&repo);

    assert!(service.capture_turn_end(turn_end(&repo.dir, "turn-1")).await.unwrap().is_some());
    let diff = service.read_turn_diff(diff_of(&repo.dir, 0, 1)).await.unwrap();
    assert!(rt::re!(r"^\+\+\+ b\/only\.txt$", "m").test(&diff));
    assert!(rt::re!(r"^\+hello$", "m").test(&diff));
}

/// a stale turn end for a turn that never started is refused
#[rt::test]
async fn r5_11_a_stale_turn_end_is_refused() {
    let repo = seeded_repo().await;
    let service = service_for(&repo);

    // The host recorded turn-2 as the started turn…
    service.capture_baseline(baseline_of(&repo.dir, "turn-2")).await.unwrap();
    // …so a late abort for turn-1 must not mint turn/1.
    assert_eq!(service.capture_turn_end(turn_end(&repo.dir, "turn-1")).await.unwrap(), None);
    assert_eq!(repo.thread_refs(THREAD).await, turn_refs(&[0]));

    assert_eq!(service.capture_turn_end(turn_end(&repo.dir, "turn-2")).await.unwrap().unwrap().turn_count, 1);
}

/// a replayed turn end is refused even with no fold rows to check
#[rt::test]
async fn r5_11_a_replayed_turn_end_is_refused() {
    let repo = seeded_repo().await;
    let service = service_for(&repo);

    service.capture_baseline(baseline_of(&repo.dir, "turn-1")).await.unwrap();
    assert!(service.capture_turn_end(turn_end(&repo.dir, "turn-1")).await.unwrap().is_some());
    let replay = service.capture_turn_end(turn_end(&repo.dir, "turn-1")).await.unwrap();
    assert_eq!(replay, None, "the second delivery of the same completion captures nothing");
    assert_eq!(repo.thread_refs(THREAD).await, turn_refs(&[0, 1]));
}

/// a non-cone sparse checkout that cannot be rebuilt fails the capture
#[rt::test]
async fn r5_20_a_non_cone_sparse_checkout_fails_the_capture() {
    let repo = temp_repo().await;
    repo.put("kept/a.txt", "a\n").await;
    repo.put("skipped/b.txt", "b\n").await;
    repo.run(&["add", "."]).await;
    repo.run(&["commit", "-qm", "initial"]).await;
    // Non-cone sparse checkout…
    repo.run(&["sparse-checkout", "init", "--no-cone"]).await;
    repo.run(&["sparse-checkout", "set", "/kept/*"]).await;
    // …plus a manual index flag, so the live index cannot be reused and the rebuild path, the one that would publish false deletions, is
    // reached.
    repo.run(&["update-index", "--assume-unchanged", "kept/a.txt"]).await;

    let result = service_for(&repo).capture_baseline(baseline(&repo.dir)).await.unwrap();
    let result = result.expect("a git project reports a result rather than skipping");
    assert_eq!(result.status, CheckpointStatus::Error, "false deletions are refused, not published");
    assert_eq!(repo.thread_refs(THREAD).await, [""; 0], "no ref was written");
}

/// a ref that survives deletion fails the prune instead of reporting success
#[rt::test]
async fn q1_42_a_surviving_ref_fails_the_prune() {
    let repo = seeded_repo().await;
    let service = service_for(&repo);
    let surviving = turn_ref(THREAD, 1);
    repo.plant(&turn_refs(&[0, 1])).await;
    // A real competing ref lock prevents deletion regardless of filesystem permissions.
    repo.put(&format!(".git/{surviving}.lock"), "another git operation\n").await;

    let error = service.prune_above(prune_to(&repo.dir, 0)).await.unwrap_err();
    let refused = error.downcast_ref::<CheckpointRefDeleteError>().unwrap_or_else(|| panic!("unexpected error: {error}"));
    assert_eq!(refused.refs, [surviving]);

    assert_eq!(repo.thread_refs(THREAD).await, turn_refs(&[0, 1]), "the refs really are still there: the rejection told the truth");
}

/// refs a prune could not delete go before the next capture, never standing in for its baseline
#[rt::test]
async fn refs_a_prune_could_not_delete_go_before_the_next_capture() {
    let repo = seeded_repo().await;
    let service = service_for(&repo);
    let stale = turn_ref(THREAD, 1);
    repo.plant(&turn_refs(&[0, 1])).await;
    let lock = format!(".git/{stale}.lock");
    repo.put(&lock, "another git operation\n").await;
    service.prune_above(prune_to(&repo.dir, 0)).await.unwrap_err();

    let next = || CaptureBaselineInput { turn_count: Some(1), ..baseline(&repo.dir) };
    let blocked = service.capture_baseline(next()).await.unwrap().unwrap();
    assert_eq!(blocked.status, CheckpointStatus::Error, "the discarded turn's ref is no baseline");

    fs::sync::rm(&path::join(&[&repo.dir, &lock]), RmOptions::default()).unwrap();
    let captured = service.capture_baseline(next()).await.unwrap().unwrap();
    assert_eq!(captured.status, CheckpointStatus::Ready);
    assert!(repo.tree(&stale).await.contains(&"untracked.txt".to_owned()), "the ref is the work tree's, not the planted commit");
}

/// a capture for a turn a revert truncated is dropped
#[rt::test]
async fn e8_a_capture_for_a_truncated_turn_is_dropped() {
    let repo = seeded_repo().await;
    let service = service_for(&repo);

    service.capture_baseline(baseline_of(&repo.dir, "turn-1")).await.unwrap();
    repo.put("tracked.txt", "turn one\n").await;
    assert!(service.capture_turn_end(turn_end(&repo.dir, "turn-1")).await.unwrap().is_some());

    // A second turn is in flight when the user rewinds to turn 1.
    service.capture_baseline(baseline_of(&repo.dir, "turn-2")).await.unwrap();
    service.prune_above(prune_to(&repo.dir, 1)).await.unwrap();

    // Its capture arrives late. It must not land a checkpoint above the target.
    repo.put("tracked.txt", "work from the truncated turn\n").await;
    let late = service.capture_turn_end(turn_end(&repo.dir, "turn-2")).await.unwrap();
    assert_eq!(late, None, "the truncated turn's capture is dropped");
    assert_eq!(repo.thread_refs(THREAD).await, turn_refs(&[0, 1]));

    // A genuinely new turn after the revert still captures.
    service.capture_baseline(baseline_of(&repo.dir, "turn-3")).await.unwrap();
    let fresh = service.capture_turn_end(turn_end(&repo.dir, "turn-3")).await.unwrap();
    assert_eq!(fresh.expect("the rewound thread can still make new checkpoints").turn_count, 2);
}

// Turn-ordered numbering: the host names the count, the refs follow it

/// a named turn count numbers the baseline and the turn end — a sparse 26 → 27 pair
#[rt::test]
async fn a_named_turn_count_numbers_a_sparse_pair() {
    let repo = seeded_repo().await;
    let service = service_for(&repo);

    // A thread resumed with 26 history turns: nothing was ever captured for them, so the first live turn (ordinal 27) is the first checkpoint
    // pair.
    let named = |turn_id: &str, turn_count: i64| CaptureBaselineInput { turn_count: Some(turn_count), ..baseline_of(&repo.dir, turn_id) };
    let ready = |turn_count: i64| {
        Some(CaptureResult { turn_count, r#ref: turn_ref(THREAD, turn_count), status: CheckpointStatus::Ready, detail: None })
    };
    assert_eq!(service.capture_baseline(named("turn-27", 26)).await.unwrap(), ready(26));
    let baseline_ref = turn_ref(THREAD, 26);
    let baseline_commit = repo.read(&["rev-parse", &baseline_ref]).await;

    repo.put("tracked.txt", "one\ntwo\n").await;
    repo.put("created.txt", "new\n").await;

    // The idempotent backstop from `turn.started` names the same count and must not recapture the tree the agent is already changing.
    assert_eq!(service.capture_baseline(named("turn-27", 26)).await.unwrap(), ready(26));
    assert_eq!(repo.read(&["rev-parse", &baseline_ref]).await, baseline_commit);

    let end = CaptureTurnEndInput { turn_count: Some(27), ..turn_end(&repo.dir, "turn-27") };
    let summary = service.capture_turn_end(end).await.unwrap().unwrap();
    assert_eq!(summary.turn_count, 27);
    assert_eq!(summary.r#ref, turn_ref(THREAD, 27));
    assert_eq!(summary.detail, None, "the numstat across the sparse pair worked");
    assert_eq!(paths(&summary.files), ["created.txt", "tracked.txt"]);
    assert_eq!(repo.thread_refs(THREAD).await, turn_refs(&[26, 27]));

    // The diff route still answers for the sparse pair…
    let diff = service.read_turn_diff(diff_of(&repo.dir, 26, 27)).await.unwrap();
    assert!(rt::re!(r"^\+\+\+ b\/created\.txt$", "m").test(&diff));
    assert!(rt::re!(r"^\+two$", "m").test(&diff));

    // …and the next turn's baseline is turn 27's completion, already there.
    assert_eq!(service.capture_baseline(named("turn-28", 27)).await.unwrap(), ready(27));
}

/// a named turn count wins over a placeholder's count and over the derived counter
#[rt::test]
async fn a_named_turn_count_wins() {
    let repo = seeded_repo().await;
    let service = service_for(&repo);

    // Derived, the next completion would be turn/1, and the placeholder says 5.
    service.capture_baseline(baseline(&repo.dir)).await.unwrap();
    let placeholder = row("turn-3", 5, "provider-diff:evt-1", CheckpointStatus::Missing, "msg-placeholder");
    let end = CaptureTurnEndInput { checkpoints: Some(Rc::new(vec![placeholder])), turn_count: Some(3), ..turn_end(&repo.dir, "turn-3") };
    let summary = service.capture_turn_end(end).await.unwrap().unwrap();

    assert_eq!(summary.turn_count, 3, "the turn's own ordinal, not 5 and not 1");
    assert_eq!(summary.assistant_message_id.as_deref(), Some("msg-placeholder"));
    assert_eq!(repo.thread_refs(THREAD).await, turn_refs(&[0, 3]));
}

/// a turn count no ref can carry is ignored, never thrown into the turn (TS's 1.5 is not an `i64`: here a count past the safe integers)
#[rt::test]
async fn a_turn_count_no_ref_can_carry_is_ignored() {
    let repo = seeded_repo().await;
    let service = service_for(&repo);

    let result = service.capture_baseline(CaptureBaselineInput { turn_count: Some(-1), ..baseline(&repo.dir) }).await.unwrap().unwrap();
    assert_eq!(result.turn_count, 0, "derived, as if no count had been named");

    // A completion is never turn/0: that is the first baseline.
    let end = CaptureTurnEndInput { turn_count: Some(0), ..turn_end(&repo.dir, "turn-1") };
    assert_eq!(service.capture_turn_end(end).await.unwrap().unwrap().turn_count, 1);

    let end = CaptureTurnEndInput { turn_count: Some(MAX_SAFE_INTEGER + 1), ..turn_end(&repo.dir, "turn-2") };
    assert_eq!(service.capture_turn_end(end).await.unwrap().unwrap().turn_count, 2);
}

/// Not in TS: a fold row with an absurd count refuses the capture with the ref's `TypeError`; it never overflows
#[rt::test]
async fn a_fold_row_with_an_absurd_count_is_refused() {
    let repo = seeded_repo().await;
    let absurd = row("turn-0", i64::MAX, "", CheckpointStatus::Ready, "msg");
    let end = CaptureTurnEndInput { checkpoints: Some(Rc::new(vec![absurd])), ..turn_end(&repo.dir, "turn-1") };
    assert_eq!(service_for(&repo).capture_turn_end(end).await.unwrap_err().name(), "TypeError");
}

/// pruneAbove also deletes the dropped turns' own counts, however low
#[rt::test]
async fn prune_above_deletes_the_dropped_turns_own_counts() {
    let repo = seeded_repo().await;
    let service = service_for(&repo);

    // A thread checkpointed before the counts followed the turns: its 27th and 28th turns own the DENSE refs turn/1 and turn/2, and a later
    // turn owns turn/29. Rewinding to 27 turns drops the 28th and the 29th.
    repo.plant(&turn_refs(&[0, 1, 2, 29])).await;
    service.capture_baseline(CaptureBaselineInput { thread_id: "other-thread".to_owned(), ..baseline(&repo.dir) }).await.unwrap();

    service.prune_above(PruneAboveInput { dropped_turn_counts: Some(vec![2, 29]), ..prune_to(&repo.dir, 27) }).await.unwrap();

    let refs = repo.thread_refs(THREAD).await;
    assert_eq!(refs, turn_refs(&[0, 1]), "turn/2 went with its turn although it is below the target; the retained turn/1 stayed");
    assert_eq!(repo.thread_refs("other-thread").await, [turn_ref("other-thread", 0)]);
}
