use super::*;
use rt::Env;
use rt::abort::AbortController;
use rt::fs::{MkdirOptions, RmOptions};
use rt::testing::{TempDir, temp_dir};
use serde_json::json;
use std::cell::{Cell, RefCell};

fn dir() -> TempDir {
    temp_dir("orquester-secret-files-")
}
async fn real(dir: &TempDir) -> String {
    fs::realpath(dir).await.unwrap()
}
async fn text(path: &str) -> String {
    fs::read_file_to_string(path).await.unwrap()
}
async fn names(path: &str) -> Vec<String> {
    let mut names = fs::readdir(path).await.unwrap();
    sort::sort(&mut names);
    names
}
async fn mode(path: &str) -> i64 {
    fs::stat(path).await.unwrap().mode & 0o777
}
async fn mkdir(path: &str) {
    fs::mkdir(path, MkdirOptions::RECURSIVE).await.unwrap();
}
async fn git(cwd: &str, args: &[&str]) -> String {
    let mut env: Env = env::all();
    for (key, value) in [
        ("GIT_CONFIG_GLOBAL", "/dev/null"),
        ("GIT_CONFIG_NOSYSTEM", "1"),
        ("GIT_AUTHOR_NAME", "t"),
        ("GIT_AUTHOR_EMAIL", "t@example.com"),
        ("GIT_COMMITTER_NAME", "t"),
        ("GIT_COMMITTER_EMAIL", "t@example.com"),
    ] {
        env.insert(key.into(), value.into());
    }
    exec_file("git", args, ExecFileOptions { cwd: Some(cwd.into()), env: Some(env), ..Default::default() }).await.unwrap().stdout
}
async fn put(root: &str, rel: &str, content: impl AsRef<[u8]>) {
    let abs = path::join(&[root, rel]);
    mkdir(&path::dirname(&abs)).await;
    fs::write_file(&abs, content).await.unwrap();
}
async fn put_env(root: &str, rel: &str) {
    put(root, rel, "X=1\n").await;
}
#[track_caller]
fn clone_error(result: rt::Result<()>) -> CloneFileError {
    let error = result.unwrap_err();
    error.downcast_ref::<CloneFileError>().unwrap_or_else(|| panic!("expected a CloneFileError, got {error:?}")).clone()
}
fn refused_as(refusal: CloneFileRefusal) -> CloneFileRead {
    CloneFileRead::Refused { refusal }
}
fn missing(parent_exists: bool) -> CloneFileRead {
    CloneFileRead::Missing { parent_exists }
}
async fn write(root: &str, rel: &str, content: &str) -> rt::Result<()> {
    write_clone_file(root, rel, content.as_bytes(), None, Default::default()).await
}

// readCloneFile

/// readCloneFile returns content, permission bits and mtime of a regular file
#[rt::test]
async fn read_returns_content_mode_and_mtime() {
    let dir = dir();
    let root = real(&dir).await;
    put(&root, "apps/web/.env", "A=1\n").await;
    let abs = format!("{root}/apps/web/.env");
    fs::chmod(&abs, 0o640).await.unwrap();
    let read = read_clone_file(&root, "apps/web/.env").await.unwrap();
    let mtime_ms = fs::stat(&abs).await.unwrap().mtime_ms();
    assert_eq!(read, CloneFileRead::File { content: b"A=1\n".to_vec(), mode: 0o640, mtime_ms });
}

/// readCloneFile works through a clone root that is itself a symlink
#[rt::test]
async fn read_works_through_a_symlinked_root() {
    let dir = dir();
    let root = real(&dir).await;
    put(&root, "real/.env", "A=1\n").await;
    fs::symlink(&format!("{root}/real"), &format!("{root}/link")).await.unwrap();
    assert!(matches!(read_clone_file(&format!("{root}/link"), ".env").await.unwrap(), CloneFileRead::File { .. }));
}

/// readCloneFile refuses a symlinked file, even one pointing inside the clone
#[rt::test]
async fn read_refuses_a_symlinked_file() {
    let dir = dir();
    let root = real(&dir).await;
    put_env(&root, ".env.real").await;
    fs::symlink(&format!("{root}/.env.real"), &format!("{root}/.env")).await.unwrap();
    assert_eq!(read_clone_file(&root, ".env").await.unwrap(), refused_as(CloneFileRefusal::Symlink));
}

/// readCloneFile refuses a symlink escaping the clone
#[rt::test]
async fn read_refuses_an_escaping_symlink() {
    let dir = dir();
    let base = real(&dir).await;
    let root = format!("{base}/clone");
    mkdir(&root).await;
    put(&base, "outside/.env", "SECRET=outside\n").await;
    fs::symlink(&format!("{base}/outside/.env"), &format!("{root}/.env")).await.unwrap();
    fs::symlink(&format!("{base}/outside"), &format!("{root}/cfg")).await.unwrap();
    assert_eq!(read_clone_file(&root, ".env").await.unwrap(), refused_as(CloneFileRefusal::Symlink));
    assert_eq!(read_clone_file(&root, "cfg/.env").await.unwrap(), refused_as(CloneFileRefusal::Symlink));
}

/// readCloneFile refuses a symlinked parent directory, also when the file is missing
#[rt::test]
async fn read_refuses_a_symlinked_parent() {
    let dir = dir();
    let root = real(&dir).await;
    put_env(&root, "real/.env").await;
    mkdir(&format!("{root}/a")).await;
    fs::symlink(&format!("{root}/real"), &format!("{root}/a/linked")).await.unwrap();
    assert_eq!(read_clone_file(&root, "a/linked/.env").await.unwrap(), refused_as(CloneFileRefusal::Symlink));
    assert_eq!(read_clone_file(&root, "a/linked/.env.nope").await.unwrap(), refused_as(CloneFileRefusal::Symlink));
}

/// readCloneFile refuses a directory
#[rt::test]
async fn read_refuses_a_directory() {
    let dir = dir();
    let root = real(&dir).await;
    mkdir(&format!("{root}/.env")).await;
    assert_eq!(read_clone_file(&root, ".env").await.unwrap(), refused_as(CloneFileRefusal::NotAFile));
}

/// readCloneFile refuses a file over the size limit and reads one exactly at it
#[rt::test]
async fn read_enforces_the_size_limit() {
    let dir = dir();
    let root = real(&dir).await;
    put(&root, "big", vec![0; SECRET_FILE_MAX_BYTES + 1]).await;
    put(&root, "edge", vec![65; SECRET_FILE_MAX_BYTES]).await;
    assert_eq!(read_clone_file(&root, "big").await.unwrap(), refused_as(CloneFileRefusal::TooLarge));
    let CloneFileRead::File { content, .. } = read_clone_file(&root, "edge").await.unwrap() else { panic!("not a file") };
    assert_eq!(content.len(), SECRET_FILE_MAX_BYTES);
}

/// readCloneFile reports an unreadable file
#[rt::test]
async fn read_reports_an_unreadable_file() {
    let dir = dir();
    let root = real(&dir).await;
    // As in TS: root reads anything.
    if rt::process::getuid() == 0 {
        return;
    }
    put_env(&root, ".env").await;
    fs::chmod(&format!("{root}/.env"), 0o000).await.unwrap();
    assert_eq!(read_clone_file(&root, ".env").await.unwrap(), refused_as(CloneFileRefusal::Unreadable));
}

/// readCloneFile reports missing files and whether their folder exists
#[rt::test]
async fn read_reports_missing_files() {
    let dir = dir();
    let root = real(&dir).await;
    mkdir(&format!("{root}/apps/web")).await;
    put_env(&root, "afile").await;
    assert_eq!(read_clone_file(&root, "apps/web/.env").await.unwrap(), missing(true));
    assert_eq!(read_clone_file(&root, ".env").await.unwrap(), missing(true));
    assert_eq!(read_clone_file(&root, "apps/api/.env").await.unwrap(), missing(false));
    assert_eq!(read_clone_file(&root, "afile/.env").await.unwrap(), missing(false));
    assert_eq!(read_clone_file(&format!("{root}/nope"), ".env").await.unwrap(), missing(false));
}

/// readCloneFile throws on a path that fails secretFilePathProblem
#[rt::test]
async fn read_fails_on_a_bad_path() {
    let dir = dir();
    let root = real(&dir).await;
    for bad in ["../.env", "/etc/passwd", "a/../.env", ".git/config", "a\\b", ""] {
        let error = read_clone_file(&root, bad).await.unwrap_err();
        assert!(error.message().contains("Invalid secret file path"), "{bad}: {error}");
    }
}

// writeCloneFile

/// writeCloneFile creates a new file 0600 without leaving temp files
#[rt::test]
async fn write_creates_a_new_file() {
    let dir = dir();
    let root = real(&dir).await;
    mkdir(&format!("{root}/apps")).await;
    write(&root, "apps/.env", "A=1\n").await.unwrap();
    assert_eq!(text(&format!("{root}/apps/.env")).await, "A=1\n");
    assert_eq!(mode(&format!("{root}/apps/.env")).await, 0o600);
    assert_eq!(names(&format!("{root}/apps")).await, [".env"]);
}

/// writeCloneFile replaces atomically and keeps the given mode
#[rt::test]
async fn write_replaces_and_keeps_the_mode() {
    let dir = dir();
    let root = real(&dir).await;
    let abs = format!("{root}/.env");
    put(&root, ".env", "OLD=1\n").await;
    fs::chmod(&abs, 0o644).await.unwrap();
    let before = fs::stat(&abs).await.unwrap();
    let CloneFileRead::File { mode, .. } = read_clone_file(&root, ".env").await.unwrap() else { panic!("not a file") };
    write_clone_file(&root, ".env", b"NEW=2\n", Some(mode), Default::default()).await.unwrap();
    let after = fs::stat(&abs).await.unwrap();
    assert_eq!(text(&abs).await, "NEW=2\n");
    assert_eq!(after.mode & 0o777, 0o644);
    assert_ne!(after.ino, before.ino, "a new inode means the content arrived by rename");
    assert_eq!(names(&root).await, [".env"]);
}

/// writeCloneFile sets exactly the mode given, regardless of the umask
#[rt::test]
async fn write_sets_exactly_the_mode() {
    let dir = dir();
    let root = real(&dir).await;
    write_clone_file(&root, ".env", b"A=1\n", Some(0o664), Default::default()).await.unwrap();
    assert_eq!(mode(&format!("{root}/.env")).await, 0o664);
}

/// writeCloneFile refuses a symlink target and never writes through it
#[rt::test]
async fn write_refuses_a_symlink_target() {
    let dir = dir();
    let base = real(&dir).await;
    let root = format!("{base}/clone");
    mkdir(&root).await;
    put(&base, "outside.txt", "untouched").await;
    fs::symlink(&format!("{base}/outside.txt"), &format!("{root}/.env")).await.unwrap();
    assert_eq!(clone_error(write(&root, ".env", "A=1\n").await).refusal, Some(CloneFileRefusal::Symlink));
    assert_eq!(text(&format!("{base}/outside.txt")).await, "untouched");
    assert!(fs::lstat(&format!("{root}/.env")).await.unwrap().is_symbolic_link());
    assert_eq!(names(&root).await, [".env"]);
}

/// writeCloneFile refuses a symlinked parent directory
#[rt::test]
async fn write_refuses_a_symlinked_parent() {
    let dir = dir();
    let base = real(&dir).await;
    let root = format!("{base}/clone");
    mkdir(&root).await;
    mkdir(&format!("{base}/elsewhere")).await;
    fs::symlink(&format!("{base}/elsewhere"), &format!("{root}/cfg")).await.unwrap();
    assert_eq!(clone_error(write(&root, "cfg/.env", "A=1\n").await).refusal, Some(CloneFileRefusal::Symlink));
    assert!(names(&format!("{base}/elsewhere")).await.is_empty());
}

/// writeCloneFile never creates directories
#[rt::test]
async fn write_never_creates_directories() {
    let dir = dir();
    let root = real(&dir).await;
    let error = clone_error(write(&root, "apps/web/.env", "A=1\n").await);
    assert!(error.parent_missing);
    assert_eq!(error.refusal, None);
    assert!(names(&root).await.is_empty());
}

/// writeCloneFile refuses a directory target and oversized content
#[rt::test]
async fn write_refuses_a_directory_and_oversized_content() {
    let dir = dir();
    let root = real(&dir).await;
    mkdir(&format!("{root}/.env")).await;
    assert_eq!(clone_error(write(&root, ".env", "A=1\n").await).refusal, Some(CloneFileRefusal::NotAFile));
    let big = write_clone_file(&root, ".env.big", &vec![0; SECRET_FILE_MAX_BYTES + 1], None, Default::default()).await;
    assert_eq!(clone_error(big).refusal, Some(CloneFileRefusal::TooLarge));
    assert!(write(&root, "../x", "A=1\n").await.unwrap_err().message().contains("Invalid secret file path"));
}

/// a path crossing into a nested repository or worktree is refused as outside, for reads and writes
#[rt::test]
async fn a_nested_repository_is_outside() {
    let dir = dir();
    let root = real(&dir).await;
    // A nested repo (a .git directory) and a linked worktree / submodule (a .git file).
    put(&root, "vendor/lib/.git/HEAD", "ref: refs/heads/main\n").await;
    put(&root, "vendor/lib/.env", "NESTED=1\n").await;
    put(&root, "wt/.git", "gitdir: /elsewhere\n").await;
    put(&root, "wt/deep/.env", "WT=1\n").await;
    put(&root, "apps/.env", "OK=1\n").await;
    for nested in ["vendor/lib/.env", "wt/deep/.env", "wt/missing/.env"] {
        assert_eq!(read_clone_file(&root, nested).await.unwrap(), refused_as(CloneFileRefusal::Outside), "{nested}");
    }
    let ordinary = read_clone_file(&root, "apps/.env").await.unwrap();
    assert!(matches!(ordinary, CloneFileRead::File { .. }), "an ordinary folder is fine");
    for nested in ["vendor/lib/.env", "wt/deep/.env.new"] {
        assert_eq!(clone_error(write(&root, nested, "X=1\n").await).refusal, Some(CloneFileRefusal::Outside), "{nested}");
    }
    assert_eq!(text(&format!("{root}/vendor/lib/.env")).await, "NESTED=1\n");
    assert_eq!(names(&format!("{root}/wt/deep")).await, [".env"]);
    // `.git` itself is never a managed path segment, in any case.
    let error = read_clone_file(&root, "sub/.GIT/config").await.unwrap_err();
    assert!(error.message().contains("Invalid secret file path"));
}

/// writeCloneFile createOnly creates a missing file, and never replaces one that appeared
#[rt::test]
async fn create_only_never_replaces() {
    let dir = dir();
    let root = real(&dir).await;
    let abs = format!("{root}/.env");
    let create_only = || WriteCloneFileOptions { create_only: true, ..Default::default() };
    write_clone_file(&root, ".env", b"A=1\n", None, create_only()).await.unwrap();
    assert_eq!(text(&abs).await, "A=1\n");
    assert_eq!(mode(&abs).await, 0o600);
    assert_eq!(names(&root).await, [".env"], "no temp file left");
    // A file already there (the user's own, created after the service decided to copy): left alone.
    let error = clone_error(write_clone_file(&root, ".env", b"B=2\n", None, create_only()).await);
    assert!(error.exists);
    assert_eq!(error.refusal, None);
    assert_eq!(text(&abs).await, "A=1\n");
    // Even a dangling symlink at the path is never replaced nor followed.
    fs::symlink(&format!("{root}/nowhere"), &format!("{root}/.env.local")).await.unwrap();
    let error = clone_error(write_clone_file(&root, ".env.local", b"B=2\n", None, create_only()).await);
    assert_eq!(error.refusal, Some(CloneFileRefusal::Symlink));
    assert_eq!(names(&root).await, [".env", ".env.local"]);
}

/// A filesystem without hard links; `fill` as told.
struct NoLinks(Fill);
enum Fill {
    Fails,
    /// Another file takes the path's place, then the write fails.
    Swapped(String),
    Writes,
}
#[async_trait(?Send)]
impl CreateFromIo for NoLinks {
    async fn link(&self, _existing_path: &str, _new_path: &str) -> rt::Result<()> {
        Err(Error::new("no hard links").with_code("EPERM"))
    }
    async fn fill(&self, handle: &FileHandle, content: &[u8], _file_mode: u32) -> rt::Result<()> {
        match &self.0 {
            Fill::Fails => Err(Error::new("disk full").with_code("ENOSPC")),
            Fill::Swapped(abs) => {
                fs::unlink(abs).await?;
                fs::write_file(abs, "USER=raced\n").await?;
                Err(Error::new("I/O error").with_code("EIO"))
            }
            Fill::Writes => handle.write_file(content).await,
        }
    }
}

/// createFrom without hard links: a create whose write fails leaves no partial file, and never removes another one
#[rt::test]
async fn create_from_without_hard_links() {
    let dir = dir();
    let root = real(&dir).await;
    let (tmp, abs) = (format!("{root}/.env.tmp"), format!("{root}/.env"));
    fs::write_file(&tmp, "A=1\n").await.unwrap();
    let create = |fill: Fill| create_from(&tmp, &abs, b"A=1\n", 0o600, Some(Rc::new(NoLinks(fill))));
    assert_eq!(create(Fill::Fails).await.unwrap_err().code(), Some("ENOSPC"));
    assert_eq!(names(&root).await, [".env.tmp"], "the truncated target this call created is gone");

    // A file already there: left alone (EEXIST), whatever the write would have done.
    fs::write_file(&abs, "USER=own\n").await.unwrap();
    assert!(clone_error(create(Fill::Fails).await).exists);
    assert_eq!(text(&abs).await, "USER=own\n");

    // A file that replaced the one just created (another inode) before the failure: not removed.
    fs::rm(&abs, RmOptions::new()).await.unwrap();
    assert_eq!(create(Fill::Swapped(abs.clone())).await.unwrap_err().code(), Some("EIO"));
    assert_eq!(text(&abs).await, "USER=raced\n");

    // Without a failure the fallback creates the file whole.
    fs::rm(&abs, RmOptions::new()).await.unwrap();
    create(Fill::Writes).await.unwrap();
    assert_eq!(text(&abs).await, "A=1\n");
}

/// writeCloneFile containedIn refuses a clone root whose realpath leaves the workspaces root
#[rt::test]
async fn contained_in_refuses_an_escaping_root() {
    let dir = dir();
    let base = real(&dir).await;
    let workspaces = format!("{base}/workspaces");
    let (inside, escaped) = (format!("{workspaces}/acme/inside"), format!("{workspaces}/acme/escaped"));
    mkdir(&inside).await;
    mkdir(&format!("{base}/elsewhere")).await;
    // A project directory that is a symlink to somewhere outside the workspaces root.
    fs::symlink(&format!("{base}/elsewhere"), &escaped).await.unwrap();
    let options = || WriteCloneFileOptions { contained_in: Some(workspaces.clone()), ..Default::default() };
    write_clone_file(&inside, ".env", b"A=1\n", None, options()).await.unwrap();
    assert_eq!(text(&format!("{inside}/.env")).await, "A=1\n");
    let error = clone_error(write_clone_file(&escaped, ".env", b"A=1\n", None, options()).await);
    assert_eq!(error.refusal, Some(CloneFileRefusal::Outside));
    assert!(names(&format!("{base}/elsewhere")).await.is_empty());
}

// scanCandidates / trackedPaths (real git)

async fn make_repo(dir: &TempDir) -> String {
    let root = format!("{}/repo", real(dir).await);
    mkdir(&root).await;
    git(&root, &["init", "-q", "-b", "main"]).await;
    put(&root, ".gitignore", ".env*\n!.env.example\n!loose/.env\nnode_modules/\n.claude/\nnested/\n").await;
    put(&root, "README.md", "hi\n").await;
    put(&root, "config/.env", "TRACKED=1\n").await;
    git(&root, &["add", ".gitignore", "README.md"]).await;
    git(&root, &["add", "-f", "config/.env"]).await;
    git(&root, &["commit", "-q", "-m", "init"]).await;
    root
}

/// scanCandidates lists ignored .env files at any depth and nothing else
#[rt::test]
async fn scan_lists_ignored_env_files() {
    let dir = dir();
    let root = make_repo(&dir).await;
    put_env(&root, ".env").await;
    put_env(&root, ".env.local").await;
    put_env(&root, ".env.we ird").await;
    put_env(&root, ".env.example").await; // a template, and not ignored
    put_env(&root, ".env.sample").await; // ignored, but a template
    put_env(&root, ".envrc").await; // ignored, not .env / .env.*
    put_env(&root, "x.env").await;
    put_env(&root, "apps/web/.env.production").await;
    put_env(&root, "apps/web/.env.production.template").await;
    put_env(&root, "loose/.env").await; // untracked, not ignored
    put_env(&root, "node_modules/pkg/.env").await;
    put_env(&root, "apps/web/node_modules/pkg/.env.local").await;
    // A linked worktree and a nested repository with their own .env files.
    git(&root, &["worktree", "add", "-q", ".claude/worktrees/w1", "-b", "w1"]).await;
    put_env(&root, ".claude/worktrees/w1/.env").await;
    mkdir(&format!("{root}/nested")).await;
    git(&format!("{root}/nested"), &["init", "-q"]).await;
    put_env(&root, "nested/.env").await;
    // Even when the nested repo is not ignored, git does not descend into it.
    mkdir(&format!("{root}/vendor/lib")).await;
    git(&format!("{root}/vendor/lib"), &["init", "-q"]).await;
    put_env(&root, "vendor/lib/.env").await;
    // A removed worktree's leftover files (no .git): git walks it like any ignored folder.
    put_env(&root, ".claude/worktrees/wf_leftover/MatsSmileFront/.env").await;
    put_env(&root, ".claude/worktrees/wf_leftover/MatsSmileFront/.env.test").await;
    // Other agent-tool folders, at any depth and any case.
    put_env(&root, ".codex/.env").await;
    put_env(&root, "apps/web/.Cursor/.env").await;

    assert_eq!(scan_candidates(&root, None, None).await, [".env", ".env.local", ".env.we ird", "apps/web/.env.production"]);
}

fn answering(stdout: &str) -> GitRunner {
    let stdout = stdout.to_string();
    Rc::new(move |_, _, _| {
        let stdout = stdout.clone();
        Box::pin(async move { Ok(stdout) })
    })
}
fn failing(message: &'static str) -> GitRunner {
    Rc::new(move |_, _, _| Box::pin(async move { Err(Error::new(message)) }))
}

/// scanCandidates returns [] outside a repository or when git fails
#[rt::test]
async fn scan_is_empty_when_git_fails() {
    let dir = dir();
    let root = real(&dir).await;
    put_env(&root, ".env").await;
    assert!(scan_candidates(&root, None, None).await.is_empty());
    assert!(scan_candidates(&root, Some(failing("timeout")), None).await.is_empty());
}

/// scanCandidates filters, dedupes and sorts what git returns
#[rt::test]
async fn scan_filters_dedupes_and_sorts() {
    let entries =
        ["b/.env", "a/.env.local", "b/.env", "nested/", "node_modules/x/.env", ".env.example", "a/.git/../.env", "c/.env\u{1}", ""];
    let runner = answering(&entries.join("\0"));
    assert_eq!(scan_candidates("/clone", Some(runner), None).await, ["a/.env.local", "b/.env"]);
}

/// trackedPaths matches names literally, including glob characters
#[rt::test]
async fn tracked_matches_names_literally() {
    let dir = dir();
    let root = make_repo(&dir).await;
    put_env(&root, "a*b/.env").await;
    put_env(&root, "[x].env").await;
    put_env(&root, "sub/inner.txt").await;
    put_env(&root, ".env.local").await;
    git(&root, &["add", "-f", "a*b/.env", "[x].env", "sub/inner.txt"]).await;
    git(&root, &["commit", "-q", "-m", "weird"]).await;
    let asked = ["a*b/.env", "a?b/.env", "[x].env", "x.env", "sub", ".env.local", "config/.env", "nope/.env"].map(String::from);
    let mut tracked: Vec<String> = tracked_paths(&root, &asked, None, None).await.unwrap().into_iter().collect();
    sort::sort(&mut tracked);
    assert_eq!(tracked, ["[x].env", "a*b/.env", "config/.env"]);
}

/// trackedPaths skips git for no paths and rejects when git fails (never 'nothing tracked' on a guess)
#[rt::test]
async fn tracked_skips_git_for_no_paths_and_fails_with_git() {
    let calls = Rc::new(Cell::new(0));
    let counted = calls.clone();
    let counting: GitRunner = Rc::new(move |_, _, _| {
        counted.set(counted.get() + 1);
        Box::pin(async { Ok(String::new()) })
    });
    assert!(tracked_paths("/clone", &[], Some(counting), None).await.unwrap().is_empty());
    assert_eq!(calls.get(), 0);
    let asked = [".env".to_string()];
    let error = tracked_paths("/clone", &asked, Some(failing("not a git repository")), None).await.unwrap_err();
    assert_eq!(error.message(), "not a git repository");
    let dir = dir();
    assert!(tracked_paths(&real(&dir).await, &asked, None, None).await.is_err());
}

/// the git runner passes the abort signal: an aborted run rejects (the child is killed)
#[rt::test]
async fn the_git_runner_passes_the_abort_signal() {
    let dir = dir();
    let root = real(&dir).await;
    let asked = [".env".to_string()];
    let controller = AbortController::new();
    let seen: Rc<RefCell<Vec<Option<AbortSignal>>>> = Rc::default();
    let record = seen.clone();
    let recording: GitRunner = Rc::new(move |_, _, signal| {
        record.borrow_mut().push(signal);
        Box::pin(async { Ok(String::new()) })
    });
    tracked_paths(&root, &asked, Some(recording.clone()), Some(controller.signal())).await.unwrap();
    scan_candidates(&root, Some(recording), Some(controller.signal())).await;
    let seen: Vec<AbortSignal> = seen.take().into_iter().flatten().collect();
    assert_eq!(seen.len(), 2);
    assert!(seen.iter().all(|signal| !signal.aborted()));
    controller.abort();
    assert!(seen.iter().all(AbortSignal::aborted), "the caller's own signal");
    let error = default_git_runner()(root.clone(), vec!["--version".into()], Some(controller.signal())).await.unwrap_err();
    assert_eq!(error.name(), "AbortError");
    let error = tracked_paths(&root, &asked, Some(default_git_runner()), Some(controller.signal())).await.unwrap_err();
    assert_eq!(error.name(), "AbortError");
}

// parseEnv

fn env_of(text: &str) -> Option<Value> {
    Some(rt::json::to_value(&parse_env(text.as_bytes())?))
}

/// parseEnv reads plain, exported, quoted and commented assignments
#[test]
fn parse_reads_every_kind_of_assignment() {
    let text = [
        "# a comment",
        "",
        "  PLAIN=value  ",
        "export EXPORTED=1",
        "export\tTABBED = spaced value # trailing comment",
        "HASH=pa#ss",
        "EMPTY=",
        "ONLY_COMMENT= # nothing",
        r"SINGLE='lit $X \n # not a comment'",
        r#"DOUBLE="a\nb \"q\" \\ \x" # c"#,
        "TICK=`raw`",
        "dotted.key-name=ok",
        "export=is-a-key",
        "export = also",
        "CRLF=yes\r",
        "",
    ]
    .join("\n");
    assert_eq!(
        env_of(&text),
        Some(json!({
            "PLAIN": "value",
            "EXPORTED": "1",
            "TABBED": "spaced value",
            "HASH": "pa#ss",
            "EMPTY": "",
            "ONLY_COMMENT": "",
            "SINGLE": r"lit $X \n # not a comment",
            "DOUBLE": "a\nb \"q\" \\ \\x",
            "TICK": "raw",
            "dotted.key-name": "ok",
            "export": "also",
            "CRLF": "yes",
        }))
    );
}

/// parseEnv takes multi-line quoted values as one value and keeps the last assignment
#[test]
fn parse_takes_multi_line_values() {
    assert_eq!(
        env_of("KEY=\"-----BEGIN-----\nline\n-----END-----\"\nA=1\nA=2\n"),
        Some(json!({ "KEY": "-----BEGIN-----\nline\n-----END-----", "A": "2" }))
    );
    assert_eq!(env_of("S='one\ntwo'\n"), Some(json!({ "S": "one\ntwo" })));
    assert_eq!(parse_env(b"A=1\nB=2\nA=3\n").unwrap().keys().collect::<Vec<_>>(), ["A", "B"]);
}

/// parseEnv accepts empty and comment-only text and a UTF-8 BOM
#[test]
fn parse_accepts_empty_text_and_a_bom() {
    assert_eq!(env_of(""), Some(json!({})));
    assert_eq!(env_of("# only\n\n   \n"), Some(json!({})));
    assert_eq!(env_of("\u{FEFF}A=1\n"), Some(json!({ "A": "1" })));
}

/// parseEnv returns null for text that isn't KEY=VALUE
#[test]
fn parse_refuses_other_text() {
    for text in [
        "just words\n",
        "A=1\nnot an assignment\n",
        "1KEY=x\n",
        "KEY\n",
        "export KEY\n",
        "KEY: value\n",
        "A=\"unterminated\n",
        "A='unterminated\n",
        "A=\"x\" trailing\n",
        "{\n  \"json\": true\n}\n",
        "[section]\nk=v\n",
    ] {
        assert_eq!(parse_env(text.as_bytes()), None, "{text:?}");
    }
    assert_eq!(parse_env(&[0x41, 0x3d, 0xff, 0xfe, 0x0a]), None, "invalid UTF-8");
}

/// Not in the TS suite: the text is scanned as bytes here, as UTF-16 units there. Expected values are what TS answers.
#[test]
fn parse_reads_other_scripts_and_odd_blanks() {
    assert_eq!(
        env_of("A=\"\\é\\日x\\😀\" # ñ\nB=é\u{a0}\nC=x\u{a0}#y\nD=\u{3000}z #\u{3000}\n"),
        Some(json!({ "A": "\\é\\日x\\😀", "B": "é", "C": "x\u{a0}#y", "D": "z" }))
    );
    assert_eq!(env_of("export A=1\nexport\t=2\n"), Some(json!({ "A": "1", "export": "2" })));
    assert_eq!(env_of("  export  export=1"), Some(json!({ "export": "1" })));
    assert_eq!(env_of("A=1\u{2028}B=2\n"), Some(json!({ "A": "1\u{2028}B=2" })));
    assert_eq!(env_of("A=\r1\nB=\"b\"\r\n"), Some(json!({ "A": "1", "B": "b" })));
    for text in ["A='é'\u{a0}\n", "A=\"x\\", "A=\"x\\\"", "export", "\u{FEFF}\u{FEFF}A=1", "É=1", "A\r=1"] {
        assert_eq!(env_of(text), None, "{text:?}");
    }
}

// compareContents

/// compareContents reports a missing side
#[test]
fn compare_reports_a_missing_side() {
    assert_eq!(compare_contents(None, Some(b"A=1")), SecretFileCompare::Missing { side: SecretFileCompareSide::Left });
    assert_eq!(compare_contents(Some(b"A=1"), None), SecretFileCompare::Missing { side: SecretFileCompareSide::Right });
}

/// compareContents compares env files by key name only
#[test]
fn compare_names_env_keys_only() {
    let left = b"SAME=s3cr3t-same\nCHANGED=s3cr3t-left\nADDED=s3cr3t-added\n";
    let right = b"export SAME='s3cr3t-same'\nCHANGED=s3cr3t-right\nREMOVED=s3cr3t-removed\n";
    let result = rt::json::to_value(&compare_contents(Some(left), Some(right)));
    assert_eq!(
        result,
        json!({
            "format": "env",
            "keys": [
                { "key": "ADDED", "change": "added" },
                { "key": "CHANGED", "change": "changed" },
                { "key": "REMOVED", "change": "removed" },
                { "key": "SAME", "change": "same" },
            ],
        })
    );
    assert!(!result.to_string().contains("s3cr3t"));
}

fn lines(lines_added: i64, lines_removed: i64) -> SecretFileCompare {
    SecretFileCompare::Lines { lines_added, lines_removed }
}

/// compareContents counts lines when either side isn't env
#[test]
fn compare_counts_lines() {
    let result = compare_contents(Some(b"host: s3cr3t-a\nport: 1\nuser: x\n"), Some(b"host: s3cr3t-b\nport: 1\n"));
    assert_eq!(rt::json::to_value(&result), json!({ "format": "lines", "linesAdded": 2, "linesRemoved": 1 }));
    let table: &[(&[&str], &[&str], i64, i64)] = &[
        (&["a", "b", "c"], &["a", "x", "c"], 1, 1),
        (&["a", "b", "c"], &["c", "a", "b"], 1, 1),
        (&[], &["a", "b"], 0, 2),
        (&["a", "b"], &[], 2, 0),
        (&["x", "a", "b", "y"], &["a", "b"], 2, 0),
        (&["a", "b", "a", "b"], &["b", "a", "b", "a"], 1, 1),
    ];
    for (left, right, added, removed) in table {
        let compared = compare_contents(Some(left.join("\n").as_bytes()), Some(right.join("\n").as_bytes()));
        assert_eq!(compared, lines(*added, *removed), "{left:?} {right:?}");
    }
    assert_eq!(compare_contents(Some(b"A=1\n"), Some(b"not env\n")), lines(1, 1));
    assert_eq!(compare_contents(Some(&[0xff, 0x0a]), Some(&[0xff, 0x0a])), lines(0, 0));
}

/// compareContents uses order-blind counts past the line or work budget
#[test]
fn compare_falls_back_to_order_blind_counts() {
    let all: Vec<String> = (0..5001).map(|i| format!("line-{i}")).collect();
    // One moved line is cheap for an exact diff, but exceeds the line-count limit.
    let mut moved = all.clone();
    moved.rotate_left(1);
    assert_eq!(compare_contents(Some(all.join("\n").as_bytes()), Some(moved.join("\n").as_bytes())), lines(0, 0));
    // Under the line limit, reversing distinct lines exhausts the work budget.
    let short = &all[..4000];
    let reversed: Vec<String> = short.iter().rev().cloned().collect();
    assert_eq!(compare_contents(Some(short.join("\n").as_bytes()), Some(reversed.join("\n").as_bytes())), lines(0, 0));
}

// mergeEnvContents

/// mergeEnvContents keeps primary bytes and appends missing keys in first-seen order
#[test]
fn merge_appends_missing_keys() {
    let primary = b"# keep me\nA=primary\nB='quoted'";
    let merged = merge_env_contents(primary, &[b"A=other\nC=from-1\n".to_vec(), b"D=from-2\nC=ignored\n".to_vec()]).unwrap();
    let text = String::from_utf8(merged).unwrap();
    assert_eq!(text, "# keep me\nA=primary\nB='quoted'\nC=from-1\nD=from-2\n", "primary text unchanged, then a newline");
    assert_eq!(env_of(&text), Some(json!({ "A": "primary", "B": "quoted", "C": "from-1", "D": "from-2" })));
}

/// mergeEnvContents returns the primary bytes unchanged when nothing is missing
#[test]
fn merge_returns_the_primary_when_nothing_is_missing() {
    let primary = b"A=1\r\nB=2";
    assert_eq!(merge_env_contents(primary, &[b"A=9\n".to_vec()]).unwrap(), primary);
    assert_eq!(merge_env_contents(primary, &[]).unwrap(), primary);
}

/// mergeEnvContents returns null when any input isn't env
#[test]
fn merge_refuses_other_text() {
    assert_eq!(merge_env_contents(b"not env", &[b"A=1".to_vec()]), None);
    assert_eq!(merge_env_contents(b"A=1", &[b"B=2".to_vec(), b"not env".to_vec()]), None);
}

/// mergeEnvContents quotes values so they read back exactly
#[test]
fn merge_quotes_values_that_read_back() {
    let table = [
        ("", "K0="),
        ("plain-value_1.2/3:4@5%6+7,8=9", "K1=plain-value_1.2/3:4@5%6+7,8=9"),
        ("has space", "K2='has space'"),
        (" leading and trailing ", "K3=' leading and trailing '"),
        ("a#b", "K4='a#b'"),
        ("a #b", "K5='a #b'"),
        ("#start", "K6='#start'"),
        ("quote\"s", "K7='quote\"s'"),
        ("'single'", "K8=\"'single'\""),
        ("`tick`", "K9='`tick`'"),
        (r"back\slash", r"K10='back\slash'"),
        (r"\n literal", r"K11='\n literal'"),
        ("multi\nline\r\nvalue", r#"K12="multi\nline\r\nvalue""#),
        ("tab\there", r#"K13="tab\there""#),
        ("日本語 ✓", "K14='日本語 ✓'"),
        ("$HOME ${X}", "K15='$HOME ${X}'"),
        (r#"it's \ "x""#, r#"K16="it's \\ \"x\"""#),
        ("can't\nbreak \\n", r#"K17="can't\nbreak \\n""#),
        ("cr\ronly", r#"K18="cr\ronly""#),
    ];
    let other = table.map(|(_, line)| line).join("\n");
    let merged = merge_env_contents(b"BASE=1\n", &[other.into_bytes()]).unwrap();
    let reparsed = parse_env(&merged).unwrap();
    for (i, (value, _)) in table.iter().enumerate() {
        assert_eq!(reparsed.get(&format!("K{i}")).map(String::as_str), Some(*value), "merged {value:?}");
    }
    assert_eq!(reparsed.get("BASE").map(String::as_str), Some("1"));
}
