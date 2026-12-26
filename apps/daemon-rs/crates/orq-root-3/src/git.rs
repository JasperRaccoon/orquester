//! Port of apps/daemon/src/git.ts
use crate::workflows::git_remote::remote_url::strip_url_credentials;
use async_trait::async_trait;
use indexmap::{IndexMap, IndexSet};
use orq_api_5::api_pkg::{
    GitBranchesResponse, GitCommitDetail, GitDiffResponse, GitLogEntry, GitOpResult, GitStashEntry, GitStatusResponse, GitWorkingDiffResponse,
};
use orq_workflows_1::workflows::projects::{GitStatusReader, ProjectGit};
use orq_workflows_1::workflows::prompt_renderer::PromptGit;
use rt::json::{Map, Value};
use rt::process::{ExecFileOptions, ExecOutput, exec_file};
use rt::time::Timer;
use rt::{Env, ErrorClass, LocalBoxFuture, Promise, Result};
use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// [`GitRunner`]'s options.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GitRunOptions {
    pub cwd: String,
    /// The complete environment.
    pub env: Env,
    /// Bytes of each stream before git is killed (`ERR_CHILD_PROCESS_STDIO_MAXBUFFER`, with what arrived).
    pub max_buffer: usize,
    pub timeout: Option<i64>,
}

/// Runs `(file, args, options)`. It rejects as `rt::process::exec_file` does: `error.prop("stdout")`, `prop("stderr")` and the
/// numeric `prop("code")` are read (a fake builds an `rt::process::ExecException`, or an `Error` with those props).
pub type GitRunner = Rc<dyn Fn(String, Vec<String>, GitRunOptions) -> LocalBoxFuture<'static, Result<ExecOutput>>>;

/// `promisify(execFile)`: git on this host.
fn host_runner() -> GitRunner {
    Rc::new(|file, args, options| {
        let GitRunOptions { cwd, env, max_buffer, timeout } = options;
        let options = ExecFileOptions { cwd: Some(cwd), env: Some(env), max_buffer: Some(max_buffer), timeout: timeout.unwrap_or(0), ..Default::default() };
        Box::pin(exec_file(&file, &args, options))
    })
}

/// Error carrying the HTTP status the route should reply with.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GitError {
    pub status: i64,
    pub message: String,
    /// boxes: a machine-readable code for the route ("BOX_NOT_READY"); absent = GIT_ERROR.
    pub code: Option<String>,
}
impl GitError {
    /// `new GitError(status, message)`.
    pub fn new(status: i64, message: impl Into<String>) -> Self {
        Self { status, message: message.into(), code: None }
    }
    /// `new GitError(status, message, code)`.
    pub fn with_code(status: i64, message: impl Into<String>, code: impl Into<String>) -> Self {
        Self { status, message: message.into(), code: Some(code.into()) }
    }
}
impl ErrorClass for GitError {
    fn name(&self) -> Cow<'static, str> {
        "GitError".into()
    }
    fn message(&self) -> String {
        self.message.clone()
    }
    fn code(&self) -> Option<String> {
        self.code.clone()
    }
    fn props(&self) -> Map<String, Value> {
        Map::from_iter([("status".to_owned(), self.status.into())])
    }
}

// boxes: where a repository's git runs when its project lives in a box (Ephemeral AI VMs spec §8.7). A route runs git with the same
// argv, timeouts, buffer caps and error contract as the host runner. The env it is handed carries only what the service adds, never
// the host's, and the route supplies the box's own HOME and git auth.

/// What [`UntrackedFs::lstat`] tells of a path.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct UntrackedStat {
    pub is_symbolic_link: bool,
    pub is_file: bool,
}

/// The file reads `diff` needs for an untracked file, on whichever machine holds the repo.
#[async_trait(?Send)]
pub trait UntrackedFs {
    /// Path separator of that machine.
    fn sep(&self) -> &'static str;
    fn join(&self, dir: &str, file: &str) -> String;
    async fn lstat(&self, path: &str) -> Result<UntrackedStat>;
    async fn readlink(&self, path: &str) -> Result<String>;
    async fn realpath(&self, path: &str) -> Result<String>;
    /// At most the first `length` bytes of a file.
    async fn read_head(&self, path: &str, length: usize) -> Result<Vec<u8>>;
}

/// The mtime (ISO) of a file on the repo's machine; rejects when it does not exist.
pub type GitRouteMtime = Rc<dyn Fn(String) -> LocalBoxFuture<'static, Result<String>>>;

/// Where a box repository's git runs.
#[derive(Clone)]
pub struct GitExecRoute {
    pub runner: GitRunner,
    pub mtime: GitRouteMtime,
    pub fs: Rc<dyn UntrackedFs>,
}

/// The route of a `cwd`; `None` = the repo is on this host. Rejects (with the props `status` / `statusCode` and a `code`) when its
/// box cannot be reached.
pub type GitRouteResolver = Rc<dyn Fn(String) -> LocalBoxFuture<'static, Result<Option<GitExecRoute>>>>;

/// [`GitService::with_options`].
#[derive(Clone, Default)]
pub struct GitServiceOptions {
    /// `rt::process::exec_file` when `None`.
    pub runner: Option<GitRunner>,
    /// boxes: per-cwd routing to a box (`None` = every repo is on this host).
    pub route: Option<GitRouteResolver>,
}

/// [`GitService::diff`]'s options.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GitDiffOptions {
    pub staged: bool,
    /// "" reads as absent.
    pub commit: Option<String>,
}

/// [`GitService::log`]'s options.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GitLogOptions {
    pub skip: Option<i64>,
    /// 50 unless positive.
    pub limit: Option<i64>,
}

/// [`GitService::stash_create`]'s options.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GitStashCreateOptions {
    pub message: Option<String>,
    pub include_untracked: bool,
}

/// `Pick<GitService, "remoteUrl" | "topLevel">`: how a service tells which repository a project is.
#[async_trait(?Send)]
pub trait GitOriginReader {
    /// See [`GitService::remote_url`], of `origin`.
    async fn remote_url(&self, cwd: &str) -> Result<Option<String>>;
    /// See [`GitService::top_level`].
    async fn top_level(&self, cwd: &str) -> Result<Option<String>>;
}

/// Reads & mutates a project's git repo by shelling out to the system `git` binary: the data layer behind the GitHub-Desktop-style
/// Git tab. Stateless: every method takes the project dir as `cwd` (the route has already realpath-sandboxed it to fsRoot) and runs
/// git there. Shared as `Rc<GitService>`.
///
/// Conventions (mirroring AccountsService):
/// - Every call uses `exec_file` (arg array, no shell): paths/branches/SHAs are user-controlled, so there is no shell to inject into.
/// - HOME is pinned to the one `~` the daemon uses, so the per-workspace `includeIf` rule AccountsService writes (user.* +
///   core.sshCommand) is picked up: fetch/push therefore use the bound account's identity + SSH key automatically. This service does
///   NOT depend on AccountsService; when no account is bound, ambient git config is used.
/// - Every call carries the safety arguments: no fsmonitor command, and no hooks for the reads the daemon runs on its own (status
///   polling, diffs).
/// - `--no-color` + machine-readable `--porcelain`/`-z`/`--format` everywhere; rejected commands surface as a [`GitError`].
///
/// A mutation is queued behind the earlier ones of its `cwd` when its future is first polled, and then runs to its end even if that
/// future is dropped. To start one without awaiting it: `rt::spawn`.
pub struct GitService {
    /// Pinned HOME: the one `~` the daemon (and its terminals) use.
    home: String,
    /// Tail promise of each repository's mutation queue. Git protects individual files with lockfiles, but concurrent fetches can both
    /// read the same old ref and then race its compare-and-swap update. Keeping this in the shared daemon service serializes
    /// mutations across transports, browser tabs, and clients.
    mutation_tails: RefCell<IndexMap<String, Promise<()>>>,
    runner: GitRunner,
    route: Option<GitRouteResolver>,
}

impl GitService {
    /// `new GitService()`: every repo on this host.
    pub fn new() -> Rc<Self> {
        Self::with_options(GitServiceOptions::default())
    }

    /// `new GitService({ runner, route })`.
    pub fn with_options(options: GitServiceOptions) -> Rc<Self> {
        Rc::new(Self {
            home: rt::env::get("HOME").unwrap_or_else(rt::os::homedir),
            mutation_tails: RefCell::default(),
            runner: options.runner.unwrap_or_else(host_runner),
            route: options.route,
        })
    }

    // Read

    /// True iff `cwd` is inside a git work tree.
    pub async fn is_repo(&self, cwd: &str) -> Result<bool> {
        todo!("{cwd}")
    }

    /// Working-tree + index status via `git status --porcelain=v2 --branch -z`. `is_repo: false` (never an error) for a non-repo dir so
    /// the route can 200 the UI's empty state.
    pub async fn status(&self, cwd: &str) -> Result<GitStatusResponse> {
        todo!("{cwd}")
    }

    /// Unified diff for a single file. `commit` → that commit's diff; `staged` → the index diff; otherwise the working-tree diff, except
    /// for an untracked file, which git has nothing to diff against and would render as "no changes". Those get a SYNTHESIZED new-file
    /// patch built from the file's own bytes, so the viewer shows every line as an addition exactly like a staged add. (`git diff
    /// --no-index -- /dev/null <file>` produces something similar but needs a platform-specific null device and mislabels the `a/`
    /// side.)
    pub async fn diff(&self, cwd: &str, file: &str, opts: GitDiffOptions) -> Result<GitDiffResponse> {
        todo!("{cwd} {file} {opts:?}")
    }

    /// The project's uncommitted changes as ONE patch (a saved prompt's `{diff}`), plus the untracked files a patch cannot carry.
    /// `is_repo: false` (never an error) for a non-repo dir, like `status`.
    ///
    /// - The patch is the working tree against HEAD, staged and unstaged together (`git diff HEAD`). Before the first commit HEAD does
    ///   not resolve, so it is the working tree against the EMPTY tree: every tracked file whole, as the first commit would add it.
    ///   `--no-ext-diff --no-textconv` keep the user's diff drivers out of it (a patch, not a rendering) and `WORKING_DIFF_CONFIG`
    ///   their quoting, prefix and relative-path settings.
    /// - Both reads are scoped to the project dir (`-- .`). That is the whole repo when the project is the repo root; when it is not (a
    ///   project inside a larger checkout, a home directory under version control), nothing from outside the project reaches the
    ///   prompt. Paths stay repo-relative.
    /// - The patch is cut at the last line boundary within `max_bytes` UTF-8 bytes, and git is stopped once it has written enough, so a
    ///   huge diff costs a bounded read. `untracked` holds at most `WORKING_DIFF_UNTRACKED_MAX` paths.
    pub async fn working_diff(&self, cwd: &str, max_bytes: i64) -> Result<GitWorkingDiffResponse> {
        todo!("{cwd} {max_bytes}")
    }

    /// Commit log (newest first); empty for a repo with no commits.
    pub async fn log(&self, cwd: &str, opts: GitLogOptions) -> Result<Vec<GitLogEntry>> {
        todo!("{cwd} {opts:?}")
    }

    /// Full detail for one commit: metadata plus its changed files with additions/deletions (from --numstat) and status letters (from
    /// --name-status), merged by path. The name-status pass is authoritative for `path`/`old_path`/`status` (its rename form is clean
    /// `R<score>\t<old>\t<new>`, whereas numstat renders renames as `old => new` / `a/{b => c}/d`). A blank `sha` is a 400.
    pub async fn commit_detail(&self, cwd: &str, sha: &str) -> Result<GitCommitDetail> {
        todo!("{cwd} {sha}")
    }

    /// Local branches (with upstream + current flag) and remote-tracking branches.
    pub async fn branches(&self, cwd: &str) -> Result<GitBranchesResponse> {
        todo!("{cwd}")
    }

    /// The fetch URL of `remote` (`origin` when `None`), or `None` when the dir is no repo, the remote does not exist or its name is not
    /// a plain remote name. Credentials are removed ([`strip_url_credentials`]: an http(s) URL loses its whole userinfo, since a token
    /// can be the user: `https://tok@h/…` → `https://h/…`): the URL feeds trigger payloads and cards, and the account's own transport
    /// authenticates reads of it.
    pub async fn remote_url(&self, cwd: &str, remote: Option<&str>) -> Result<Option<String>> {
        todo!("{cwd} {remote:?}")
    }

    /// The work tree's top-level directory as git prints it, or `None` (not inside a work tree).
    pub async fn top_level(&self, cwd: &str) -> Result<Option<String>> {
        todo!("{cwd}")
    }

    /// The checked-out branch's short name, or `None` (detached HEAD, no repo).
    pub async fn current_branch(&self, cwd: &str) -> Result<Option<String>> {
        todo!("{cwd}")
    }

    // Mutations

    /// Stage files (or everything when `files` is empty).
    pub async fn stage(self: &Rc<Self>, cwd: &str, files: &[String]) -> Result<GitOpResult> {
        todo!("{cwd} {files:?}")
    }

    /// Unstage files (or the whole index when `files` is empty).
    pub async fn unstage(self: &Rc<Self>, cwd: &str, files: &[String]) -> Result<GitOpResult> {
        todo!("{cwd} {files:?}")
    }

    /// Commit the staged changes. Rejects a blank summary (400). A non-blank description becomes a second `-m`. Author identity is left
    /// to the ambient / includeIf config (no author flags).
    pub async fn commit(self: &Rc<Self>, cwd: &str, summary: &str, description: Option<&str>) -> Result<GitOpResult> {
        todo!("{cwd} {summary} {description:?}")
    }

    /// Discard the given files back to HEAD (400 when none). Destructive (gated by a client confirm).
    ///
    /// The paths MUST be split by trackedness first: `git restore` refuses a pathspec it doesn't know and aborts the ENTIRE invocation,
    /// so one untracked path in the list silently left every tracked file in the list unmodified (while the follow-up `clean` still
    /// deleted the untracked one). Tracked paths go through `restore --staged --worktree` (index AND worktree, so a staged add is
    /// unstaged and removed, matching GitHub Desktop), untracked paths through `clean -fd`. Either list may be empty; a path git
    /// doesn't report at all is already clean and is skipped.
    ///
    /// The status read is deliberately UNSCOPED and filtered here rather than run with the paths as a pathspec: rename detection is
    /// pathspec-limited, so `status -- moved.txt` reports a plain `A moved.txt` and hides that `kept.txt` is staged-deleted as its
    /// other half. Restoring only the new path then leaves the original deleted. Reading the whole status keeps the `R` record (new
    /// path + original) intact.
    pub async fn discard(self: &Rc<Self>, cwd: &str, files: &[String]) -> Result<GitOpResult> {
        todo!("{cwd} {files:?}")
    }

    // Stashes

    /// `git stash list`, newest first; empty for a non-repo dir.
    pub async fn stash_list(&self, cwd: &str) -> Result<Vec<GitStashEntry>> {
        todo!("{cwd}")
    }

    /// Stash the working tree (optionally including untracked files).
    pub async fn stash_create(self: &Rc<Self>, cwd: &str, opts: GitStashCreateOptions) -> Result<GitOpResult> {
        todo!("{cwd} {opts:?}")
    }

    /// Apply a stash, keeping it in the list. `index`: a request's value that is no integer is `-1` here, refused like any negative one
    /// (400), as is a blank `sha`; 409 unless `stash@{index}` still names the commit `sha`.
    pub async fn stash_apply(self: &Rc<Self>, cwd: &str, index: i64, sha: &str) -> Result<GitOpResult> {
        todo!("{cwd} {index} {sha}")
    }

    /// Apply a stash and drop it on success. Arguments: see [`GitService::stash_apply`].
    pub async fn stash_pop(self: &Rc<Self>, cwd: &str, index: i64, sha: &str) -> Result<GitOpResult> {
        todo!("{cwd} {index} {sha}")
    }

    /// Delete a stash without applying it. Arguments: see [`GitService::stash_apply`].
    pub async fn stash_drop(self: &Rc<Self>, cwd: &str, index: i64, sha: &str) -> Result<GitOpResult> {
        todo!("{cwd} {index} {sha}")
    }

    /// Fetch all remotes, pruning stale tracking refs.
    pub async fn fetch(self: &Rc<Self>, cwd: &str) -> Result<GitOpResult> {
        todo!("{cwd}")
    }

    /// Pull the current branch as two explicit steps in one mutation slot: fetch every remote (pruning stale refs), then merge the
    /// current branch's upstream. Using `merge` after the explicit fetch avoids `git pull` performing a second, redundant fetch. This
    /// pins reconciliation to GitHub-Desktop-style merge: fast-forward when possible, otherwise create a merge commit, never opening an
    /// editor (`--no-edit`). A conflict exits non-zero (→ GitError → the UI's error banner) and remains in the working tree to resolve
    /// and commit.
    pub async fn pull(self: &Rc<Self>, cwd: &str) -> Result<GitOpResult> {
        todo!("{cwd}")
    }

    /// Push the current branch. When there is no upstream git exits non-zero with a helpful message; we surface that stderr rather than
    /// auto-setting upstream.
    pub async fn push(self: &Rc<Self>, cwd: &str) -> Result<GitOpResult> {
        todo!("{cwd}")
    }

    /// Switch branches. Rejects an empty branch (400).
    pub async fn checkout(self: &Rc<Self>, cwd: &str, branch: &str) -> Result<GitOpResult> {
        todo!("{cwd} {branch}")
    }
}

#[async_trait(?Send)]
impl GitStatusReader for GitService {
    async fn status(&self, cwd: &str) -> Result<GitStatusResponse> {
        GitService::status(self, cwd).await
    }
}
#[async_trait(?Send)]
impl ProjectGit for GitService {
    async fn current_branch(&self, cwd: &str) -> Result<Option<String>> {
        GitService::current_branch(self, cwd).await
    }
}
#[async_trait(?Send)]
impl PromptGit for GitService {
    async fn working_diff(&self, cwd: &str, max_bytes: i64) -> Result<GitWorkingDiffResponse> {
        GitService::working_diff(self, cwd, max_bytes).await
    }
}
#[async_trait(?Send)]
impl GitOriginReader for GitService {
    async fn remote_url(&self, cwd: &str) -> Result<Option<String>> {
        GitService::remote_url(self, cwd, None).await
    }
    async fn top_level(&self, cwd: &str) -> Result<Option<String>> {
        GitService::top_level(self, cwd).await
    }
}

/// The empty tree's SHA-1 id.
const EMPTY_TREE_SHA1: &str = "4b825dc642cb6eb9a060e54bf8d69288fbee4904";

/// `-c` pins for `working_diff`'s patch, so the daemon user's own git config cannot reshape what a prompt receives: paths never
/// C-quoted (`core.quotePath` would escape every non-ASCII name), the standard `a/`/`b/` prefixes (`diff.noprefix`,
/// `diff.mnemonicPrefix`, and git ≥ 2.45's `diff.srcPrefix`/`diff.dstPrefix`; an older git ignores a key it does not know), and
/// repo-relative paths (`diff.relative`).
const WORKING_DIFF_CONFIG: &[&str] = &[
    "-c",
    "core.quotePath=false",
    "-c",
    "diff.noprefix=false",
    "-c",
    "diff.mnemonicPrefix=false",
    "-c",
    "diff.relative=false",
    "-c",
    "diff.srcPrefix=a/",
    "-c",
    "diff.dstPrefix=b/",
];

/// Subcommands whose hooks are part of what the user asked for (a commit runs its pre-commit hook, a push its pre-push hook, …).
/// Every other git the daemon runs (the git panel's status polling, diffs, logs, branch lists) is a read.
const HOOKED_COMMANDS: &[&str] = &["add", "checkout", "clean", "commit", "fetch", "merge", "push", "reset", "restore", "stash"];

/// `working_diff`'s `untracked` is capped here: a prompt wants a list, not an un-ignored build dir's inventory.
const WORKING_DIFF_UNTRACKED_MAX: usize = 1000;

/// The untracked listing's read cap: room for the capped count of PATH_MAX-long paths, and no more.
const UNTRACKED_LIST_READ_BYTES: usize = WORKING_DIFF_UNTRACKED_MAX * 4097;

/// Largest untracked file rendered as a synthetic patch: the 1 MB cap the file browser's read route uses. Beyond it (or for binary
/// content) the viewer gets git's own binary placeholder instead of megabytes of `+` lines.
const UNTRACKED_DIFF_CAP: usize = 1024 * 1024;

/// A working-diff request's `maxBytes` as [`working_diff_max_bytes`] takes it: TS's `string | number | undefined`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum MaxBytesInput<'a> {
    #[default]
    Absent,
    Text(&'a str),
    Number(f64),
}
impl<'a> From<&'a str> for MaxBytesInput<'a> {
    fn from(raw: &'a str) -> Self {
        Self::Text(raw)
    }
}
impl<'a> From<Option<&'a str>> for MaxBytesInput<'a> {
    fn from(raw: Option<&'a str>) -> Self {
        raw.map_or(Self::Absent, Self::Text)
    }
}
impl From<f64> for MaxBytesInput<'_> {
    fn from(raw: f64) -> Self {
        Self::Number(raw)
    }
}
impl From<i64> for MaxBytesInput<'_> {
    fn from(raw: i64) -> Self {
        Self::Number(raw as f64)
    }
}

/// The `maxBytes` of a working-diff request: an integer (read like `parseInt`), `GIT_WORKING_DIFF_DEFAULT_MAX_BYTES` when absent or
/// unreadable, clamped to `[1, GIT_WORKING_DIFF_MAX_BYTES]`.
pub fn working_diff_max_bytes<'a>(raw: impl Into<MaxBytesInput<'a>>) -> i64 {
    todo!("{:?}", raw.into())
}

/// Per-connection filter for the `/events` stream: `project.git.changed` carries a whole status blob that is noise to everyone except
/// the clients watching that project, so it is delivered only to them and passes through untouched for every other event.
///
/// The decision is made on the event's real `type`. The substring test is only a cheap gate so no unrelated event pays for a JSON
/// parse: deciding on the substring ALONE silently dropped any event whose *payload* happened to quote that literal (a terminal
/// echoing it, a to-do naming it), and dropped it on every unscoped stream, i.e. all of them.
pub fn passes_git_event_filter(data: &str, watched_project: Option<&str>) -> bool {
    todo!("{} {watched_project:?}", data.len())
}

/// How often a WATCHED project's status is re-read.
const WATCH_INTERVAL_MS: i64 = 2000;

/// One watched project. Its identity (`Rc::ptr_eq`) tells a poll that its loop was replaced.
#[derive(Default)]
struct Watched {
    subscribers: Cell<i64>,
    timer: RefCell<Option<Timer>>,
    previous: RefCell<Option<String>>,
    stopped: Cell<bool>,
}

/// `onChange(path, status)`.
pub type GitStatusChanged = Rc<dyn Fn(&str, &GitStatusResponse)>;

/// Refcounted per-project status poller behind the `project.git.changed` event. Shared as `Rc<GitWatcher>`.
///
/// Two properties make this cheap enough to run in the daemon: it polls ONLY projects at least one `/events?project=…` client is
/// currently looking at (subscribe/unsubscribe are refcounted, so several clients on one project cost one poll loop), and it emits
/// only when the SERIALIZED status actually differs, so an idle repo is silent. Polling rather than `fs.watch` is deliberate:
/// recursive watches are unportable and a busy repo (a build writing into the tree) would fire thousands of times per second.
///
/// Each loop is a self-rescheduling timeout, never an interval: a status read that takes longer than the period must not stack up
/// behind itself. The timer is `unref`ed so a watcher can never hold the process open at shutdown.
pub struct GitWatcher {
    watched: RefCell<IndexMap<String, Rc<Watched>>>,
    git: Rc<dyn GitStatusReader>,
    on_change: GitStatusChanged,
}

impl GitWatcher {
    /// `git`: a [`GitService`], or a test's fake.
    pub fn new(git: Rc<dyn GitStatusReader>, on_change: GitStatusChanged) -> Rc<Self> {
        Rc::new(Self { watched: RefCell::default(), git, on_change })
    }

    /// Register interest in `path`, starting the poll loop on the first subscriber.
    pub fn subscribe(self: &Rc<Self>, path: &str) {
        todo!("{path}")
    }

    /// Drop one subscriber; the last one out stops and forgets the loop.
    pub fn unsubscribe(&self, path: &str) {
        todo!("{path}")
    }

    /// Stop every loop (daemon shutdown).
    pub fn stop(&self) {
        todo!()
    }
}
