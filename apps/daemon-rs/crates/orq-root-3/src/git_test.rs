use super::*;
use rt::fs::{MkdirOptions, read_file_to_string, stat, symlink};
use rt::json::to_value;
use rt::process::SpawnSyncOptions;
use rt::promise::{Deferred, Promise};
use rt::testing::{TempDir, temp_dir};
use rt::time::advance;
use serde_json::json;

type Calls = Rc<RefCell<Vec<Vec<String>>>>;

/// `git args…` in `dir`, without the user's own config; its trimmed stdout.
pub(crate) async fn run(dir: &str, args: &[&str]) -> String {
    run_with(dir, args, &[]).await
}
async fn run_with(dir: &str, args: &[&str], vars: &[(&str, &str)]) -> String {
    let mut env = rt::env::all();
    env.extend(vars.iter().map(|(name, value)| ((*name).into(), (*value).into())));
    env.insert("HOME".into(), dir.into());
    env.insert("GIT_CONFIG_GLOBAL".into(), "/dev/null".into());
    let options = ExecFileOptions { cwd: Some(dir.into()), env: Some(env), ..Default::default() };
    exec_file("git", args, options).await.unwrap_or_else(|error| panic!("git {args:?}: {error}")).stdout.trim().to_owned()
}
/// A throwaway repository with no commit.
pub(crate) async fn init() -> TempDir {
    let dir = temp_dir("orq-git-test-");
    run(&dir, &["init", "-q", "-b", "main"]).await;
    dir
}
/// A throwaway git repo with one commit; never the repo this code lives in.
async fn temp_repo() -> TempDir {
    let dir = init().await;
    for [key, value] in [["user.email", "test@example.com"], ["user.name", "Test"], ["commit.gpgsign", "false"]] {
        run(&dir, &["config", key, value]).await;
    }
    dir.write("kept.txt", "one\n");
    run(&dir, &["add", "-A"]).await;
    run(&dir, &["commit", "-qm", "root"]).await;
    dir
}
fn files(paths: &[&str]) -> Vec<String> {
    paths.iter().map(|path| (*path).to_owned()).collect()
}
async fn read(dir: &TempDir, file: &str) -> String {
    read_file_to_string(&dir.join(file)).await.unwrap()
}
async fn missing(path: &str) -> bool {
    stat(path).await.is_err_and(|error| error.code() == Some("ENOENT"))
}

/// a status leaves the index alone, so a git command someone runs meanwhile finds it unlocked
#[rt::test]
async fn a_status_leaves_the_index_alone_so_a_git_command_someone_runs_meanwhile_finds_it_unlocked() {
    let dir = temp_repo().await;
    // Same content under a new time: a plain `git status` locks the index to note it down.
    let file = std::fs::File::options().write(true).open(dir.join("kept.txt")).unwrap();
    file.set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_000)).unwrap();
    let index = || std::fs::read(dir.join(".git/index")).unwrap();
    let before = index();
    let git = GitService::with_options(GitServiceOptions::default());
    assert!(git.status(&dir).await.unwrap().files.is_empty());
    assert!(index() == before);
}

/// Strips per-invocation safety options before matching native Git commands.
fn without_safety_args(argv: Vec<String>) -> Vec<String> {
    let mut index = 0;
    while argv.get(index).is_some_and(|arg| arg == "-c")
        && argv.get(index + 1).is_some_and(|arg| arg.starts_with("core.fsmonitor=") || arg.starts_with("core.hooksPath="))
    {
        index += 2;
    }
    argv[index..].to_vec()
}
fn with_runner<F: Future<Output = Result<ExecOutput>> + 'static>(runner: impl Fn(Vec<String>, GitRunOptions) -> F + 'static) -> Rc<GitService> {
    let runner: GitRunner = Rc::new(move |_, argv, options| Box::pin(runner(without_safety_args(argv), options)));
    GitService::with_options(GitServiceOptions { runner: Some(runner), ..Default::default() })
}
/// A GitService whose git invocations are answered by `reply` (their stdout).
fn fake_git(reply: impl Fn(&[String]) -> String + 'static) -> (Rc<GitService>, Calls) {
    let calls = Calls::default();
    let seen = calls.clone();
    let git = with_runner(move |args, _| {
        let stdout = reply(&args);
        seen.borrow_mut().push(args);
        async { Ok(ExecOutput { stdout, stderr: String::new() }) }
    });
    (git, calls)
}
fn nul(records: &[&str]) -> String {
    records.iter().map(|record| format!("{record}\0")).collect()
}
/// Two commands that end when they are told to, and the cwds they were started in.
#[allow(clippy::type_complexity)]
fn held_git() -> (Rc<GitService>, Rc<RefCell<Vec<String>>>, [Deferred<Result<ExecOutput>>; 2]) {
    let calls = Rc::new(RefCell::new(Vec::new()));
    let commands = [Deferred::new(), Deferred::new()];
    let (seen, held) = (calls.clone(), commands.clone());
    let git = with_runner(move |_, options| {
        seen.borrow_mut().push(options.cwd);
        held[seen.borrow().len() - 1].promise()
    });
    (git, calls, commands)
}
fn fetch(git: &Rc<GitService>, cwd: &'static str) -> Promise<Result<GitOpResult>> {
    let git = git.clone();
    rt::spawn(async move { git.fetch(cwd).await })
}
fn done_output() -> Result<ExecOutput> {
    Ok(ExecOutput { stdout: String::new(), stderr: String::new() })
}
fn git_status_of<T: std::fmt::Debug>(result: Result<T>) -> i64 {
    result.unwrap_err().downcast_ref::<GitError>().expect("a GitError").status
}
/// A line of `text` is exactly `line`.
fn has_line(text: &str, line: &str) -> bool {
    text.lines().any(|other| other == line)
}
async fn working_diff(dir: &str) -> GitWorkingDiffResponse {
    GitService::new().working_diff(dir, GIT_WORKING_DIFF_DEFAULT_MAX_BYTES).await.unwrap()
}

/// status preserves porcelain branch metadata and paths
#[rt::test]
async fn status_of_porcelain_records() {
    let (git, _) = fake_git(|_| {
        nul(&[
            "# branch.head main",
            "# branch.upstream origin/main",
            "# branch.ab +2 -1",
            "1 .M N... 100644 100644 100644 abc def file with spaces.txt",
            "2 R. N... 100644 100644 100644 abc def R100 renamed file.txt",
            "original file.txt",
            "? untracked.txt",
        ])
    });
    assert_eq!(
        to_value(&git.status("/repo").await.unwrap()),
        json!({
            "isRepo": true, "branch": "main", "detached": false, "upstream": "origin/main",
            "ahead": 2, "behind": 1, "lastFetched": null,
            "files": [
                { "path": "file with spaces.txt", "status": "modified", "staged": false, "unstaged": true },
                { "path": "renamed file.txt", "oldPath": "original file.txt", "status": "renamed", "staged": true, "unstaged": false },
                { "path": "untracked.txt", "status": "untracked", "staged": false, "unstaged": true }
            ]
        })
    );
}

/// status retains its empty state for non-repositories and bare repositories
#[rt::test]
async fn status_without_a_work_tree() {
    let dir = temp_dir("orq-git-test-");
    let service = GitService::new();
    assert_eq!(service.status(&dir).await.unwrap(), GitStatusResponse::default());
    run(&dir, &["init", "--bare", "-q", &dir]).await;
    assert_eq!(service.status(&dir).await.unwrap(), GitStatusResponse::default());
}

/// serializes concurrent git mutations in the same repository
#[rt::test(paused)]
async fn mutations_of_one_repository_queue() {
    let (git, calls, commands) = held_git();
    let first = fetch(&git, "/repo");
    advance(0).await;
    let second = fetch(&git, "/repo");
    advance(0).await;
    assert_eq!(*calls.borrow(), ["/repo"]);

    commands[0].resolve(done_output());
    first.await.unwrap();
    advance(0).await;
    assert_eq!(*calls.borrow(), ["/repo", "/repo"]);
    commands[1].resolve(done_output());
    second.await.unwrap();
}

/// allows git mutations in different repositories to run concurrently
#[rt::test(paused)]
async fn different_repositories_run_concurrently() {
    let (git, calls, commands) = held_git();
    let (first, second) = (fetch(&git, "/repo-a"), fetch(&git, "/repo-b"));
    advance(0).await;
    assert_eq!(*calls.borrow(), ["/repo-a", "/repo-b"]);
    for command in &commands {
        command.resolve(done_output());
    }
    first.await.unwrap();
    second.await.unwrap();
}

/// continues a repository queue after an earlier mutation fails
#[rt::test(paused)]
async fn a_failure_does_not_stop_the_queue() {
    let (git, calls, commands) = held_git();
    let first = fetch(&git, "/repo");
    advance(0).await;
    let second = fetch(&git, "/repo");
    advance(0).await;

    commands[0].resolve(Err(Error::new("fetch failed").with_prop("stderr", "fetch failed")));
    assert!(first.await.unwrap_err().message().contains("fetch failed"));
    advance(0).await;
    assert_eq!(*calls.borrow(), ["/repo", "/repo"]);
    commands[1].resolve(done_output());
    second.await.unwrap();
}

/// discard touches only the requested paths, never the rest of the tree
#[rt::test]
async fn discard_only_the_requested_paths() {
    let dir = temp_repo().await;
    dir.write("kept.txt", "discard this edit\n");
    dir.write("unrelated.txt", "keep this work\n");
    GitService::new().discard(&dir, &files(&["kept.txt"])).await.unwrap();
    assert_eq!(read(&dir, "kept.txt").await, "one\n");
    assert_eq!(read(&dir, "unrelated.txt").await, "keep this work\n");
}

/// discard of a folder pathspec covers the entries beneath it
#[rt::test]
async fn discard_a_folder() {
    let dir = temp_repo().await;
    dir.write("src/a.txt", "original\n");
    run(&dir, &["add", "src/a.txt"]).await;
    run(&dir, &["commit", "-qm", "source"]).await;
    dir.write("src/a.txt", "changed\n");
    let new = dir.write("src/new.txt", "untracked\n");
    dir.write("kept.txt", "unrelated work\n");
    GitService::new().discard(&dir, &files(&["src/"])).await.unwrap();
    assert_eq!(read(&dir, "src/a.txt").await, "original\n");
    assert!(missing(&new).await);
    assert_eq!(read(&dir, "kept.txt").await, "unrelated work\n");
}

/// discard fails when git does, instead of reporting success
#[rt::test]
async fn discard_reports_a_failed_git() {
    let dir = temp_repo().await;
    dir.write("kept.txt", "still changed\n");
    dir.write(".git/index.lock", ""); // another git is running
    let git = GitService::new();
    let error = git.discard(&dir, &files(&["kept.txt"])).await.unwrap_err();
    let error = error.downcast_ref::<GitError>().unwrap();
    assert!(error.status == 500 && error.message.contains("index.lock"), "{}", error.message);
    assert_eq!(git_status_of(git.discard(&dir.join(".git"), &files(&["kept.txt"])).await), 500, "the status read failed");
}

/// before the first commit, staged files can be unstaged and discarded
#[rt::test]
async fn staged_files_before_the_first_commit() {
    let dir = init().await;
    for file in ["a.txt", "b.txt", "[ab].txt"] {
        dir.write(file, "one\n");
    }
    let git = GitService::new();
    let listed = async || run(&dir, &["status", "--porcelain"]).await;

    git.stage(&dir, &[]).await.unwrap();
    git.unstage(&dir, &files(&["[ab].txt"])).await.unwrap();
    assert_eq!(listed().await, "A  a.txt\nA  b.txt\n?? [ab].txt");
    git.unstage(&dir, &[]).await.unwrap();
    assert_eq!(listed().await, "?? [ab].txt\n?? a.txt\n?? b.txt");

    git.stage(&dir, &files(&["a.txt", "[ab].txt"])).await.unwrap();
    dir.write("[ab].txt", "two\n");
    git.discard(&dir, &files(&["[ab].txt", "b.txt"])).await.unwrap();
    assert_eq!(listed().await, "A  a.txt");
    assert!(missing(&dir.join("[ab].txt")).await);

    // A submodule's own files are not the project's to throw away.
    let module = &dir.join("module");
    run(&dir, &["init", "-q", module]).await;
    run(module, &["-c", "user.name=Test", "-c", "user.email=test@example.com", "commit", "-q", "--allow-empty", "-m", "root"]).await;
    dir.write("module/mine.txt", "one\n");
    dir.write(".gitmodules", "[submodule \"module\"]\n\tpath = module\n\turl = ./module\n");
    git.stage(&dir, &[]).await.unwrap();
    git.discard(&dir, &files(&["module"])).await.unwrap();
    assert_eq!(listed().await, "A  .gitmodules\nA  a.txt\n?? module/");
    assert!(!missing(&dir.join("module/mine.txt")).await);
}

/// a project below the repo's top directory: stage, unstage, diff and discard act on the paths status lists
#[rt::test]
async fn a_project_below_the_top_directory() {
    let dir = temp_repo().await;
    // `[ab].txt` read as a glob would name a.txt too.
    for file in ["site/kept.txt", "site/a.txt", "site/[ab].txt"] {
        dir.write(file, "one\n");
    }
    run(&dir, &["add", "-A"]).await;
    run(&dir, &["commit", "-qm", "site"]).await;
    for file in ["kept.txt", "site/kept.txt", "site/a.txt", "site/[ab].txt"] {
        dir.write(file, "two\n");
    }
    dir.write("site/new.txt", "untracked\n");
    let (git, site) = (GitService::new(), &dir.join("site"));
    let mut listed: Vec<String> = git.status(site).await.unwrap().files.into_iter().map(|file| file.path).collect();
    listed.sort();
    assert_eq!(listed, ["kept.txt", "site/[ab].txt", "site/a.txt", "site/kept.txt", "site/new.txt"]);
    let mut listed: Vec<String> = git.status_in_project(site).await.unwrap().files.into_iter().map(|file| file.path).collect();
    listed.sort();
    assert_eq!(listed, ["../kept.txt", "[ab].txt", "a.txt", "kept.txt", "new.txt"]);
    assert_eq!(git.working_diff(site, 1_000).await.unwrap().untracked, ["site/new.txt"]);
    assert_eq!(git.working_diff_in_project(site, 1_000).await.unwrap().untracked, ["new.txt"]);

    for (file, in_project, line) in [
        ("kept.txt", false, "diff --git a/kept.txt b/kept.txt"),
        ("site/kept.txt", false, "diff --git a/site/kept.txt b/site/kept.txt"),
        ("kept.txt", true, "diff --git a/site/kept.txt b/site/kept.txt"),
        ("site/new.txt", false, "+untracked"),
        ("new.txt", true, "+untracked"),
    ] {
        let diff = git.diff(site, file, GitDiffOptions { in_project, ..Default::default() }).await.unwrap().diff;
        assert!(has_line(&diff, line), "{file} {in_project}: {diff}");
    }

    git.stage(site, &files(&["site/[ab].txt", "site/new.txt"])).await.unwrap();
    assert_eq!(run(&dir, &["diff", "--cached", "--name-only"]).await, "site/[ab].txt\nsite/new.txt");
    git.unstage(site, &files(&["site/[ab].txt", "site/new.txt"])).await.unwrap();
    assert_eq!(run(&dir, &["diff", "--cached", "--name-only"]).await, "");
    assert_eq!(git_status_of(git.stage(site, &files(&[""])).await), 500, "an empty path is not the whole tree");

    git.discard(site, &files(&["kept.txt", "site/[ab].txt", "site/new.txt"])).await.unwrap();
    assert_eq!(run(&dir, &["status", "--porcelain"]).await, "M site/a.txt\n M site/kept.txt");

    symlink("/etc/hostname", &dir.join("link")).await.unwrap();
    let outside = git.diff(site, "link", GitDiffOptions::default()).await.unwrap().diff;
    assert_eq!(outside, "", "an untracked entry outside the project is not read");
}

/// log carries parent hashes for the commit graph
#[rt::test]
async fn log_parents() {
    let dir = temp_repo().await;
    let head = || run(&dir, &["rev-parse", "HEAD"]);
    let root = head().await;
    run(&dir, &["checkout", "-qb", "feature"]).await;
    run(&dir, &["commit", "--allow-empty", "-qm", "feature"]).await;
    let feature = head().await;
    run(&dir, &["checkout", "-q", "main"]).await;
    run(&dir, &["commit", "--allow-empty", "-qm", "main"]).await;
    let main = head().await;
    run(&dir, &["merge", "--no-ff", "feature", "-m", "merge"]).await;
    run(&dir, &["tag", "v1"]).await;

    let entries = GitService::new().log(&dir, GitLogOptions::default()).await.unwrap();
    assert_eq!(entries[0].parents, [main, feature]);
    assert_eq!(entries[0].refs, ["main", "v1"]);
    assert_eq!(entries.iter().find(|entry| entry.sha == root).unwrap().parents.len(), 0);
}

/// branches report divergence from the upstream and omit remote HEAD aliases
#[rt::test]
async fn branches_divergence() {
    let dir = temp_repo().await;
    for args in [
        &["branch", "solo"][..],
        &["checkout", "-qb", "upstream"],
        &["commit", "--allow-empty", "-qm", "remote work"],
        &["remote", "add", "origin", &dir],
        &["update-ref", "refs/remotes/origin/main", "HEAD"],
        &["symbolic-ref", "refs/remotes/origin/HEAD", "refs/remotes/origin/main"],
        &["checkout", "-q", "main"],
        &["branch", "-D", "upstream"],
        &["commit", "--allow-empty", "-qm", "local work"],
        &["commit", "--allow-empty", "-qm", "more local work"],
        &["branch", "--set-upstream-to=origin/main", "main"],
    ] {
        run(&dir, args).await;
    }
    assert_eq!(
        to_value(&GitService::new().branches(&dir).await.unwrap()),
        json!({
            "current": "main",
            "local": [
                { "name": "main", "current": true, "ahead": 2, "behind": 1, "upstream": "origin/main" },
                { "name": "solo", "current": false, "ahead": 0, "behind": 0 }
            ],
            "remote": ["origin/main"]
        })
    );
}

/// commitDetail reports Unicode renames and binary changes
#[rt::test]
async fn commit_detail_files() {
    let dir = temp_repo().await;
    run(&dir, &["mv", "kept.txt", "näme with ünicode.txt"]).await;
    run(&dir, &["commit", "-qm", "original name"]).await;
    run(&dir, &["mv", "näme with ünicode.txt", "renamed ünicode.txt"]).await;
    dir.write("logo.png", [0, 1, 2]);
    run(&dir, &["add", "logo.png"]).await;
    run(&dir, &["commit", "-qm", "rename and binary"]).await;

    let detail = GitService::new().commit_detail(&dir, "HEAD").await.unwrap();
    assert_eq!(
        to_value(&detail.files),
        json!([
            { "path": "logo.png", "status": "added", "additions": 0, "deletions": 0, "binary": true },
            { "path": "renamed ünicode.txt", "oldPath": "näme with ünicode.txt", "status": "renamed", "additions": 0, "deletions": 0, "binary": false }
        ])
    );
}

/// a merge commit's files and their diffs are its changes against the first parent
#[rt::test]
async fn a_merge_commit_against_its_first_parent() {
    let dir = temp_repo().await;
    run(&dir, &["checkout", "-qb", "feature"]).await;
    dir.write("new.txt", "new\n");
    run(&dir, &["rm", "-q", "kept.txt"]).await;
    run(&dir, &["add", "new.txt"]).await;
    run(&dir, &["commit", "-qm", "feature"]).await;
    run(&dir, &["checkout", "-q", "main"]).await;
    run(&dir, &["merge", "-q", "--no-ff", "feature", "-m", "merge"]).await;

    let git = GitService::new();
    assert_eq!(
        to_value(&git.commit_detail(&dir, "HEAD").await.unwrap().files),
        json!([
            { "path": "kept.txt", "status": "deleted", "additions": 0, "deletions": 1, "binary": false },
            { "path": "new.txt", "status": "added", "additions": 1, "deletions": 0, "binary": false }
        ])
    );
    let diff = git.diff(&dir, "new.txt", GitDiffOptions { commit: Some("HEAD".into()), ..Default::default() }).await.unwrap().diff;
    assert!(has_line(&diff, "+new"), "{diff}");
}

/// a renamed file's diff is against the file it was
#[rt::test]
async fn a_renamed_files_diff() {
    let dir = temp_repo().await;
    dir.write("site/old [a].txt", "1\n2\n3\n4\n");
    run(&dir, &["add", "-A"]).await;
    run(&dir, &["commit", "-qm", "site"]).await;
    run(&dir, &["mv", "site/old [a].txt", "site/new.txt"]).await;
    dir.write("site/new.txt", "1\n2\n3\n4\n5\n");
    run(&dir, &["add", "-A"]).await;

    let git = GitService::new();
    let site = &dir.join("site");
    let renamed = async |file: &str, options: GitDiffOptions| {
        let diff = git.diff(site, file, options).await.unwrap().diff;
        assert!(has_line(&diff, "rename from site/old [a].txt"), "{diff}");
        let changed: Vec<&str> = diff.lines().filter(|line| line.starts_with(['+', '-']) && !line.starts_with("+++") && !line.starts_with("---")).collect();
        assert_eq!(changed, ["+5"]);
    };
    renamed("site/new.txt", GitDiffOptions { staged: true, ..Default::default() }).await;
    renamed("new.txt", GitDiffOptions { staged: true, in_project: true, ..Default::default() }).await;
    run(&dir, &["commit", "-qm", "rename"]).await;
    renamed("site/new.txt", GitDiffOptions { commit: Some("HEAD".into()), ..Default::default() }).await;
}

/// a copied file's diff is against the file it came from, and discarding it leaves that file's changes
#[rt::test]
async fn a_copied_files_diff() {
    let dir = temp_repo().await;
    run(&dir, &["config", "diff.renames", "copies"]).await;
    dir.write("source.txt", "1\n2\n3\n4\n");
    run(&dir, &["add", "-A"]).await;
    run(&dir, &["commit", "-qm", "source"]).await;
    dir.write("copy.txt", "1\n2\n3\n4\n5\n");
    dir.write("source.txt", "1\n2\n3\n4\nsource\n");
    run(&dir, &["add", "-A"]).await;

    let git = GitService::new();
    let copied = async |options: GitDiffOptions| {
        let diff = git.diff(&dir, "copy.txt", options).await.unwrap().diff;
        assert!(has_line(&diff, "copy from source.txt"), "{diff}");
        let changed: Vec<&str> = diff.lines().filter(|line| line.starts_with(['+', '-']) && !line.starts_with("+++") && !line.starts_with("---")).collect();
        assert_eq!(changed, ["+5"]);
    };
    copied(GitDiffOptions { staged: true, ..Default::default() }).await;
    run(&dir, &["commit", "-qm", "copy"]).await;
    copied(GitDiffOptions { commit: Some("HEAD".into()), ..Default::default() }).await;

    run(&dir, &["reset", "-q", "--soft", "HEAD^"]).await;
    git.discard(&dir, &files(&["copy.txt"])).await.unwrap();
    assert_eq!(run(&dir, &["status", "--porcelain"]).await, "M  source.txt");
}

/// a commit's files and their diffs do not follow the user's diff.relative
#[rt::test]
async fn a_commit_ignores_diff_relative() {
    let dir = temp_repo().await;
    dir.write("site/page.txt", "one\n");
    dir.write("kept.txt", "two\n");
    run(&dir, &["add", "-A"]).await;
    run(&dir, &["commit", "-qm", "site"]).await;
    run(&dir, &["config", "diff.relative", "true"]).await;

    let (git, site) = (GitService::new(), &dir.join("site"));
    assert_eq!(
        to_value(&git.commit_detail(site, "HEAD").await.unwrap().files),
        json!([
            { "path": "kept.txt", "status": "modified", "additions": 1, "deletions": 1, "binary": false },
            { "path": "site/page.txt", "status": "added", "additions": 1, "deletions": 0, "binary": false }
        ])
    );
    let diff = git.diff(site, "kept.txt", GitDiffOptions { commit: Some("HEAD".into()), ..Default::default() }).await.unwrap().diff;
    assert!(has_line(&diff, "+two"), "{diff}");
}

/// stash list returns newest first with branch and named or default message
#[rt::test]
async fn stash_list_newest_first() {
    let dir = temp_repo().await;
    let date = "2026-08-16T17:13:07+02:00";
    let dated = [("GIT_AUTHOR_DATE", date), ("GIT_COMMITTER_DATE", date)];
    let root = run(&dir, &["rev-parse", "--short", "HEAD"]).await;
    dir.write("kept.txt", "unnamed work\n");
    run_with(&dir, &["stash", "push"], &dated).await;
    let first = run(&dir, &["rev-parse", "refs/stash"]).await;
    run(&dir, &["checkout", "-qb", "feature"]).await;
    dir.write("kept.txt", "named work\n");
    run_with(&dir, &["stash", "push", "-m", "work in progress"], &dated).await;
    let second = run(&dir, &["rev-parse", "refs/stash"]).await;

    let entries = GitService::new().stash_list(&dir).await.unwrap();
    assert_eq!(
        to_value(&entries),
        json!([
            { "index": 0, "sha": second, "branch": "feature", "message": "work in progress", "date": date },
            { "index": 1, "sha": first, "branch": "main", "message": format!("{root} root"), "date": date }
        ])
    );
}

/// stash mutations reject invalid index or missing identity before invoking git
#[rt::test]
async fn stash_refuses_a_bad_identity() {
    let (git, calls) = fake_git(|_| String::new());
    // (A fractional index is no `i64`; the route refuses it.)
    assert_eq!(git_status_of(git.stash_apply("/repo", -1, "sha").await), 400);
    assert_eq!(git_status_of(git.stash_apply("/repo", 0, "").await), 400);
    assert_eq!(calls.borrow().len(), 0);
}

/// a stash op refuses (409) when the index no longer resolves at all
#[rt::test]
async fn stash_refuses_a_gone_index() {
    let dir = temp_repo().await;
    assert_eq!(git_status_of(GitService::new().stash_drop(&dir, 9, "old-sha").await), 409);
}

/// What a [`GitWatcher`] polls in a test: `status`, and how often it was read.
#[derive(Default)]
struct FakeStatus {
    status: RefCell<GitStatusResponse>,
    reads: Cell<usize>,
    failing: Cell<bool>,
}
#[async_trait(?Send)]
impl GitStatusReader for FakeStatus {
    async fn status(&self, _: &str) -> Result<GitStatusResponse> {
        self.reads.set(self.reads.get() + 1);
        if self.failing.get() {
            return Err(GitError::new(409, "box unreachable").into());
        }
        Ok(self.status.borrow().clone())
    }
}
#[async_trait(?Send)]
impl WatchedGit for FakeStatus {
    async fn content_stamp(&self, _: &str, _: &[GitFileChange]) -> Result<String> {
        Ok(String::new())
    }
}
impl FakeStatus {
    fn set_files(&self, paths: &[&str]) {
        self.status.borrow_mut().files = paths.iter().map(|path| GitFileChange { path: (*path).into(), ..Default::default() }).collect();
    }
}
#[allow(clippy::type_complexity)]
fn watch() -> (Rc<FakeStatus>, Rc<GitWatcher>, Rc<RefCell<Vec<Vec<String>>>>) {
    let git = Rc::new(FakeStatus::default());
    let seen = Rc::new(RefCell::new(Vec::new()));
    let log = seen.clone();
    let on_change: GitStatusChanged = Rc::new(move |_, status| log.borrow_mut().push(status.files.iter().map(|file| file.path.clone()).collect()));
    (git.clone(), GitWatcher::new(git, on_change), seen)
}

/// watcher polls only while subscribed, and only emits on a real change
#[rt::test(paused)]
async fn watcher_polls_while_subscribed() {
    let (git, watcher, seen) = watch();
    watcher.subscribe("/repo");
    watcher.subscribe("/repo"); // a second client shares the one loop
    advance(2_000).await;
    assert_eq!(seen.borrow().len(), 0, "an unchanged repo stays silent (the first read only seeds)");

    git.set_files(&["a.txt"]);
    advance(2_000).await;
    assert_eq!(*seen.borrow(), [["a.txt"]], "one emit per actual change");
    advance(2_000).await;
    assert_eq!(seen.borrow().len(), 1, "no repeat emits while the status holds still");

    watcher.unsubscribe("/repo");
    git.set_files(&["a.txt", "b.txt"]);
    advance(2_000).await;
    assert_eq!(seen.borrow().len(), 2, "one remaining subscriber keeps the loop alive");

    watcher.unsubscribe("/repo");
    let reads_at_stop = git.reads.get();
    git.set_files(&["a.txt", "b.txt", "c.txt"]);
    advance(2_000).await;
    assert_eq!(git.reads.get(), reads_at_stop, "the last unsubscribe stops polling entirely");
    assert_eq!(seen.borrow().len(), 2);
}

/// watcher emits on recovery what changed while the status read failed
#[rt::test(paused)]
async fn watcher_emits_on_recovery() {
    let (git, watcher, seen) = watch();
    git.set_files(&["a.txt"]);
    watcher.subscribe("/repo");
    advance(2_000).await;
    git.failing.set(true);
    advance(2_000).await;
    git.failing.set(false);
    advance(2_000).await;
    assert_eq!(seen.borrow().len(), 0, "nothing changed meanwhile");
    git.failing.set(true);
    advance(2_000).await;
    git.failing.set(false);
    git.set_files(&["b.txt"]);
    advance(2_000).await;
    assert_eq!(*seen.borrow(), [["b.txt"]]);

    git.failing.set(true);
    watcher.subscribe("/unread"); // its first read fails
    advance(2_000).await;
    watcher.unsubscribe("/repo");
    git.failing.set(false);
    git.set_files(&["c.txt"]);
    advance(2_000).await;
    assert_eq!(*seen.borrow(), [["b.txt"], ["c.txt"]], "with no baseline, recovery emits");
    watcher.stop();
}

/// Reads a real repository and changes it by the poll: `kept.txt` is written again after the second one.
struct Rewritten {
    git: Rc<GitService>,
    polls: Cell<u32>,
    file: String,
}
#[async_trait(?Send)]
impl GitStatusReader for Rewritten {
    async fn status(&self, cwd: &str) -> Result<GitStatusResponse> {
        self.git.status(cwd).await
    }
}
#[async_trait(?Send)]
impl WatchedGit for Rewritten {
    async fn content_stamp(&self, cwd: &str, files: &[GitFileChange]) -> Result<String> {
        let stamp = self.git.content_stamp(cwd, files).await?;
        self.polls.set(self.polls.get() + 1);
        if self.polls.get() == 2 {
            rt::fs::sync::write_file(&self.file, "three\n")?;
        }
        Ok(stamp)
    }
}

/// watcher emits when a changed file is written again
///
/// (The poll interval passes for real: a paused clock would run out while git's processes work.)
#[rt::test]
async fn watcher_emits_when_a_changed_file_is_written_again() {
    let dir = temp_repo().await;
    let site = dir.join("site"); // below the repo's top directory
    rt::fs::sync::mkdir(&site, MkdirOptions::default()).unwrap();
    dir.write("kept.txt", "two\n");
    let reader = Rc::new(Rewritten { git: GitService::new(), polls: Cell::default(), file: dir.join("kept.txt") });
    let changed: Deferred<Vec<String>> = Deferred::new();
    let (announced, polled) = (changed.clone(), reader.clone());
    let on_change: GitStatusChanged = Rc::new(move |_, status| {
        assert_eq!(polled.polls.get(), 3, "nothing was written before");
        announced.resolve(status.files.iter().map(|file| file.path.clone()).collect());
    });
    let watcher = GitWatcher::new(reader, on_change);
    watcher.subscribe(&site);
    assert_eq!(changed.promise().await, ["kept.txt"]);
    watcher.stop();
}

/// a project's content stamp follows it into its own repository
#[rt::test]
async fn a_content_stamp_follows_into_its_own_repository() {
    let dir = temp_repo().await;
    dir.write("site/a.txt", "a\n");
    let site = &dir.join("site");
    let git = GitService::new();
    let stamp = async || git.content_stamp(site, &git.status(site).await.unwrap().files).await.unwrap();
    assert_ne!(stamp().await, "");

    run(&dir, &["-C", "site", "init", "-q"]).await;
    stamp().await;
    assert_ne!(stamp().await, "", "read below the new top directory");
}

/// a content stamp covers every changed file, past the hundredth too
#[rt::test]
async fn a_content_stamp_covers_every_file() {
    let dir = temp_repo().await;
    for i in 0..101 {
        dir.write(&format!("f{i:03}.txt"), "");
    }
    let git = GitService::new();
    let files = git.status(&dir).await.unwrap().files;
    assert_eq!(files.last().unwrap().path, "f100.txt");
    let before = git.content_stamp(&dir, &files).await.unwrap();
    rt::fs::utimes(&dir.join("f100.txt"), 0, 0).await.unwrap();
    assert_ne!(git.content_stamp(&dir, &files).await.unwrap(), before);
}

/// the /events filter routes by event TYPE, not by a substring of the payload
#[test]
fn events_filter_by_type() {
    let event = |r#type: &str, payload: Value| json!({ "id": "1", "channel": "projects", "type": r#type, "createdAt": "now", "payload": payload }).to_string();

    let change = event("project.git.changed", json!({ "path": "/ws/proj", "status": {} }));
    assert!(passes_git_event_filter(&change, Some("/ws/proj")), "the subscriber gets it");
    assert!(!passes_git_event_filter(&change, Some("/ws/other")), "another project's does not");
    assert!(!passes_git_event_filter(&change, None), "an unscoped stream does not");

    // The regression: an UNRELATED event whose payload merely quotes the literal.
    let echo = json!({ "id": "1", "channel": "projects", "type": "session.output", "payload": { "project.git.changed": 1 } }).to_string();
    assert!(passes_git_event_filter(&echo, None), "must not be swallowed on a plain stream");
    assert!(passes_git_event_filter(&echo, Some("/ws/proj")), "nor on a scoped one");

    assert!(passes_git_event_filter(&event("daemon.heartbeat", json!({})), None));
    assert!(passes_git_event_filter("{\"project.git.changed\" oops", None), "unparseable: deliver");
}

/// watcher ignores a lastFetched-only change (the background auto-fetch)
#[rt::test(paused)]
async fn watcher_ignores_last_fetched() {
    let (git, watcher, seen) = watch();
    git.status.borrow_mut().last_fetched = Some("2026-08-16T10:00:00.000Z".into());
    watcher.subscribe("/repo");
    advance(2_000).await;
    git.status.borrow_mut().last_fetched = Some("2026-08-16T10:01:00.000Z".into()); // a fetch touched .git/FETCH_HEAD
    advance(2_000).await;
    assert!(git.reads.get() > 1);
    assert_eq!(seen.borrow().len(), 0, "a new FETCH_HEAD mtime alone is not a working-tree change");
    watcher.stop();
}

/// The diff of an untracked `file` of `dir`: `git diff` is empty for it, status reports it as "??".
async fn untracked_diff(dir: &str, file: &'static str) -> GitDiffResponse {
    let (git, _) = fake_git(move |args| if args[0] == "status" { nul(&[&format!("?? {file}")]) } else { String::new() });
    git.diff(dir, file, GitDiffOptions::default()).await.unwrap()
}

/// an untracked SYMLINK renders as its target string, never the target's bytes
#[rt::test]
async fn an_untracked_symlink() {
    let dir = temp_dir("orq-git-test-");
    let secret = dir.write("secret.txt", "TOP-SECRET-HOST-CONTENT\n");
    symlink(&secret, &dir.join("link.txt")).await.unwrap();
    let GitDiffResponse { diff, binary } = untracked_diff(&dir, "link.txt").await;
    assert!(!diff.contains("TOP-SECRET-HOST-CONTENT"), "the link must never be followed");
    assert!(!binary);
    assert!(diff.contains("new file mode 120000"), "a symlink is a 120000 blob, not a regular file");
    assert!(diff.ends_with(&format!("\n@@ -0,0 +1 @@\n+{secret}\n\\ No newline at end of file\n")), "{diff}");
}

/// an untracked file reached through a symlinked PARENT is refused
#[rt::test]
async fn an_untracked_file_through_a_symlinked_parent() {
    let (outside, dir) = (temp_dir("orq-git-test-"), temp_dir("orq-git-test-"));
    outside.write("host.txt", "OUTSIDE\n");
    symlink(&outside, &dir.join("elsewhere")).await.unwrap();
    assert_eq!(untracked_diff(&dir, "elsewhere/host.txt").await.diff, "", "the realpath guard rejects a file outside the repo");
}

/// an ordinary untracked file still renders as a new-file patch
#[rt::test]
async fn an_ordinary_untracked_file() {
    let dir = temp_dir("orq-git-test-");
    dir.write("new.txt", "one\ntwo\n");
    let diff = untracked_diff(&dir, "new.txt").await.diff;
    assert!(diff.contains("new file mode 100644"));
    assert!(diff.contains("@@ -0,0 +1,2 @@\n+one\n+two"));
}

/// discarding a rename restores BOTH halves (real git, throwaway repo)
#[rt::test]
async fn discard_a_rename() {
    let dir = temp_repo().await;
    run(&dir, &["mv", "kept.txt", "moved.txt"]).await;
    dir.write("extra untracked.txt", "junk\n");
    // The UI sends the path the changes list shows: the NEW one.
    GitService::new().discard(&dir, &files(&["moved.txt", "extra untracked.txt"])).await.unwrap();
    assert_eq!(run(&dir, &["status", "--porcelain"]).await, "", "working tree should be clean");
    assert_eq!(run(&dir, &["ls-files"]).await, "kept.txt", "the rename's ORIGINAL path must come back");
}

/// a stash sha mismatch is a 409 against real git, and drops nothing
#[rt::test]
async fn a_stash_sha_mismatch() {
    let dir = temp_repo().await;
    let git = GitService::new();
    dir.write("kept.txt", "changed\n");
    git.stash_create(&dir, GitStashCreateOptions { message: Some("first".into()), ..Default::default() }).await.unwrap();
    let stash = git.stash_list(&dir).await.unwrap().remove(0);

    assert_eq!(git_status_of(git.stash_drop(&dir, stash.index, &"0".repeat(40)).await), 409);
    assert_eq!(git.stash_list(&dir).await.unwrap().len(), 1, "a stale drop must not destroy a stash");
    git.stash_drop(&dir, stash.index, &stash.sha).await.unwrap();
    assert_eq!(git.stash_list(&dir).await.unwrap().len(), 0, "the matching sha still works");
}

/// workingDiffMaxBytes parses an integer, defaults, and clamps
#[test]
fn max_bytes_of_a_request() {
    for (raw, bytes) in [
        (MaxBytesInput::Absent, 65_536),
        ("".into(), 65_536),
        ("lots".into(), 65_536),
        (f64::NAN.into(), 65_536),
        ("1000".into(), 1000),
        ("1000.9".into(), 1000),
        (1000.9.into(), 1000),
        ("0".into(), 1),
        ("-5".into(), 1),
        ("524289".into(), 524_288),
        (f64::INFINITY.into(), 524_288),
    ] {
        assert_eq!(working_diff_max_bytes(raw), bytes, "{raw:?}");
    }
}

/// status failures preserve uncapped overflow and native error details
#[rt::test]
async fn status_failures() {
    let overflow =
        Error::new("stdout maxBuffer length exceeded").with_code("ERR_CHILD_PROCESS_STDIO_MAXBUFFER").with_prop("stdout", "partial").with_prop("stderr", "");
    let failed = Error::new("status failed").with_prop("code", 128).with_prop("stderr", "fatal: unable to read index");
    for (failure, message) in [(overflow, "stdout maxBuffer length exceeded"), (failed, "fatal: unable to read index")] {
        let git = with_runner(move |args, _| {
            let answer = if args[0] == "rev-parse" { Ok(ExecOutput { stdout: "true\n".into(), stderr: String::new() }) } else { Err(failure.clone()) };
            async { answer }
        });
        let error = git.status("/repo").await.unwrap_err();
        let error = error.downcast_ref::<GitError>().unwrap();
        assert_eq!((error.status, error.message.as_str()), (500, message));
    }
}

/// working diff of a directory that is not a repo is isRepo:false, never an error
#[rt::test]
async fn working_diff_outside_a_repo() {
    assert_eq!(working_diff(&temp_dir("orq-git-test-")).await, GitWorkingDiffResponse::default());
}

/// working diff of a clean repo is an empty patch with nothing untracked
#[rt::test]
async fn working_diff_of_a_clean_repo() {
    let dir = temp_repo().await;
    assert_eq!(working_diff(&dir).await, GitWorkingDiffResponse { is_repo: true, ..Default::default() });
}

/// working diff: staged and unstaged changes in ONE patch against HEAD; untracked files listed, not patched
#[rt::test]
async fn working_diff_staged_and_unstaged() {
    let dir = temp_repo().await;
    dir.write("gone.txt", "doomed\n");
    run(&dir, &["add", "gone.txt"]).await;
    run(&dir, &["commit", "-qm", "second"]).await;

    dir.write("kept.txt", "one\nunstaged edit\n"); // unstaged
    run(&dir, &["rm", "-q", "gone.txt"]).await; // staged deletion
    dir.write("staged.txt", "brand new\n");
    run(&dir, &["add", "staged.txt"]).await; // staged add,
    dir.write("staged.txt", "brand new\nedited after staging\n"); // then edited again
    dir.write("notes/todo.md", "untracked\n");
    dir.write(".gitignore", "*.log\n");
    dir.write("debug.log", "ignored\n");

    let GitWorkingDiffResponse { is_repo, diff, truncated, mut untracked } = working_diff(&dir).await;
    assert_eq!((is_repo, truncated), (true, false));
    for line in ["diff --git a/kept.txt b/kept.txt", "+unstaged edit", "deleted file mode 100644", "-doomed"] {
        assert!(has_line(&diff, line), "{line}");
    }
    // One entry for staged.txt, carrying the working tree's content: staged and unstaged together, never twice.
    assert_eq!(diff.matches("diff --git a/staged.txt b/staged.txt\n").count(), 1);
    assert!(diff.contains("\n@@ -0,0 +1,2 @@\n+brand new\n+edited after staging\n"));
    assert!(!diff.contains("todo.md") && !diff.contains("debug.log"), "untracked files are listed, not patched");
    untracked.sort_unstable();
    assert_eq!(untracked, [".gitignore", "notes/todo.md"], "ignored files are left out");
}

/// working diff before the first commit is against the empty tree
#[rt::test]
async fn working_diff_before_the_first_commit() {
    let dir = init().await;
    dir.write("a.txt", "one\n");
    run(&dir, &["add", "a.txt"]).await;
    dir.write("a.txt", "one\ntwo\n");
    dir.write("b.txt", "not added\n");
    let result = working_diff(&dir).await;
    assert_eq!((result.is_repo, result.truncated), (true, false));
    assert!(result.diff.starts_with("diff --git a/a.txt b/a.txt\nnew file mode 100644\n"));
    assert!(result.diff.contains("\n@@ -0,0 +1,2 @@\n+one\n+two\n"), "the working tree's content, whole");
    assert_eq!(result.untracked, ["b.txt"]);
}

/// working diff cuts a long patch at the last whole line within maxBytes, never mid-character
#[rt::test]
async fn working_diff_cuts_at_a_line() {
    let dir = temp_repo().await;
    // Multi-byte text, so a plain byte cut would land inside a character.
    dir.write("kept.txt", (0..400).map(|i| format!("línea {i} — ünïcödé ✓\n")).collect::<String>());
    let git = GitService::new();
    let whole = git.working_diff(&dir, GIT_WORKING_DIFF_MAX_BYTES).await.unwrap();
    assert!(!whole.truncated);
    let whole_bytes = whole.diff.len();

    for max_bytes in [1, 1000, 1001, 1002, 1003, 4096, whole_bytes - 1] {
        let cut = git.working_diff(&dir, max_bytes as i64).await.unwrap();
        assert!(cut.truncated, "{max_bytes}: truncated");
        assert!(cut.diff.len() <= max_bytes, "{max_bytes}: within the cap");
        assert!(whole.diff.starts_with(&cut.diff), "{max_bytes}: a prefix of the whole patch");
        assert!(cut.diff.is_empty() || cut.diff.ends_with('\n'), "{max_bytes}: ends on a line boundary");
        // Nothing that would have fit was left out: the next line would not have.
        let next = whole.diff[cut.diff.len()..].split('\n').next().unwrap_or_default();
        assert!(cut.diff.len() + next.len() + 1 > max_bytes, "{max_bytes}: kept all that fits");
    }
    // Exactly its own size fits whole.
    assert_eq!(git.working_diff(&dir, whole_bytes as i64).await.unwrap(), whole);
}

/// working diff stops git once a huge patch has written enough, and still cuts cleanly
#[rt::test]
async fn working_diff_stops_git_early() {
    let dir = temp_repo().await;
    // Well past the read floor (default cap + 1), so git really is killed.
    dir.write("kept.txt", (0..12_000).map(|i| format!("line {i} {}\n", "x".repeat(40))).collect::<String>());
    let git = GitService::new();
    let whole = git.working_diff(&dir, GIT_WORKING_DIFF_MAX_BYTES).await.unwrap();
    assert!(whole.diff.len() as i64 > GIT_WORKING_DIFF_DEFAULT_MAX_BYTES * 2, "the fixture is big enough");
    let cut = git.working_diff(&dir, 10_000).await.unwrap();
    assert!(cut.truncated && cut.diff.len() <= 10_000 && cut.diff.ends_with('\n'));
    assert!(whole.diff.starts_with(&cut.diff), "a clean prefix of the whole patch");
}

/// working diff of a project inside a larger checkout stays within the project
#[rt::test]
async fn working_diff_of_a_subfolder() {
    let dir = temp_repo().await;
    dir.write("site/page.txt", "v1\n");
    run(&dir, &["add", "site/page.txt"]).await;
    run(&dir, &["commit", "-qm", "site"]).await;
    dir.write("kept.txt", "outside the project\n");
    dir.write("stray.txt", "untracked, outside\n");
    dir.write("site/page.txt", "v2\n");
    dir.write("site/new.txt", "untracked, inside\n");

    let result = working_diff(&dir.join("site")).await;
    assert!(has_line(&result.diff, "diff --git a/site/page.txt b/site/page.txt"), "paths stay repo-relative");
    assert!(!result.diff.contains("kept.txt") && !result.diff.contains("outside the project"), "nothing outside the project");
    assert_eq!(result.untracked, ["site/new.txt"]);
}

/// working diff ignores the user's own diff config: no quoting, a/ b/ prefixes, repo-relative paths
#[rt::test]
async fn working_diff_ignores_diff_config() {
    let dir = temp_repo().await;
    dir.write("site/naïve-café.txt", "v1\n");
    run(&dir, &["add", "-A"]).await;
    run(&dir, &["commit", "-qm", "site"]).await;
    // Every setting that reshapes a patch's headers, set the hostile way.
    for key in ["core.quotePath", "diff.noprefix", "diff.mnemonicPrefix", "diff.relative"] {
        run(&dir, &["config", key, "true"]).await;
    }
    dir.write("site/naïve-café.txt", "v2\n");
    dir.write("site/新しい.txt", "untracked\n");

    let result = working_diff(&dir.join("site")).await;
    assert!(!result.diff.contains("\\303"), "no C-quoted bytes");
    assert!(has_line(&result.diff, "diff --git a/site/naïve-café.txt b/site/naïve-café.txt"));
    assert!(result.diff.contains("\n--- a/site/naïve-café.txt\n+++ b/site/naïve-café.txt\n"));
    assert_eq!(result.untracked, ["site/新しい.txt"]);
}

/// Writes an executable through another process: one that forks here meanwhile never holds it open for writing (ETXTBSY).
fn install(file: &str, script: &str) {
    let options = SpawnSyncOptions { input: Some(script.as_bytes().to_vec()), ..SpawnSyncOptions::default() };
    let written = rt::process::spawn_sync("/bin/sh", &["-c", "cat > \"$1\" && chmod 755 \"$1\"", "sh", file], options).unwrap();
    assert_eq!(written.status, Some(0));
}

/// a repo's own fsmonitor command and post-index-change hook never run on the daemon's reads; commit hooks still do
#[rt::test]
async fn hooks_never_run_on_reads() {
    let dir = temp_repo().await;
    let marker = |name: &str| dir.join(&format!(".git/ran-{name}"));
    // What a hostile write into .git/ (config, hooks) would plant.
    for (path, name) in [(".git/fsmonitor.sh", "fsmonitor"), (".git/hooks/post-index-change", "post-index-change"), (".git/hooks/pre-commit", "pre-commit")] {
        rt::fs::mkdir(&dir.join(".git/hooks"), MkdirOptions::RECURSIVE).await.unwrap();
        install(&dir.join(path), &format!("#!/bin/sh\ntouch '{}'\n", marker(name)));
    }
    run(&dir, &["config", "core.fsmonitor", &dir.join(".git/fsmonitor.sh")]).await;
    rt::fs::utimes(&dir.join("kept.txt"), 0, 0).await.unwrap();
    dir.write("new.txt", "untracked\n");

    let service = GitService::new();
    service.status(&dir).await.unwrap();
    service.diff(&dir, "kept.txt", GitDiffOptions::default()).await.unwrap();
    service.log(&dir, GitLogOptions::default()).await.unwrap();
    working_diff(&dir).await;
    service.branches(&dir).await.unwrap();
    for name in ["fsmonitor", "post-index-change"] {
        assert!(missing(&marker(name)).await, "{name} ran on a read");
    }

    // The user's own commit keeps the repo's hooks (and still no fsmonitor).
    dir.write("kept.txt", "two\n");
    service.stage(&dir, &files(&["kept.txt"])).await.unwrap();
    assert!(service.commit(&dir, "two", None).await.unwrap().ok);
    stat(&marker("pre-commit")).await.unwrap();
    assert!(missing(&marker("fsmonitor")).await);

    // Sanity: a plain git in the same repo does run what was planted.
    dir.write("kept.txt", "three\n");
    run(&dir, &["status"]).await;
    stat(&marker("fsmonitor")).await.unwrap();
}
