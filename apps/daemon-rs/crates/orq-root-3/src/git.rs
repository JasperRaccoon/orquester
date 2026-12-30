//! Port of apps/daemon/src/git.ts
use crate::workflows::git_remote::remote_url::strip_url_credentials;
use async_trait::async_trait;
use futures::StreamExt;
use indexmap::{IndexMap, IndexSet};
use orq_api_5::api_pkg::{
    GIT_WORKING_DIFF_DEFAULT_MAX_BYTES, GIT_WORKING_DIFF_MAX_BYTES, GitBranch, GitBranchesResponse, GitCommitDetail, GitCommitFile, GitDiffResponse, GitFileChange,
    GitFileStatus, GitLogEntry, GitOpResult, GitStashEntry, GitStatusResponse, GitWorkingDiffResponse,
};
use orq_root_1::keyed_queue::KeyedQueue;
use orq_workflows_1::workflows::projects::{GitStatusReader, ProjectGit};
use orq_workflows_1::workflows::prompt_renderer::PromptGit;
use rt::json::{Map, Value};
use rt::process::{ExecFileOptions, ExecOutput, exec_file};
use rt::time::{Timer, set_timeout};
use rt::{Env, Error, ErrorClass, LocalBoxFuture, Result, buffer, date, json, num, path, str16};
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
    fn own_keys(&self) -> &'static [&'static str] {
        &["status", "code", "name"]
    }
}

// boxes: where a repository's git runs when its project lives in a box. A route runs git with the same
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
    /// `relativeTo: "project"`: the file is relative to `cwd`, not to the repo's top directory.
    pub in_project: bool,
}

/// [`GitService::log`]'s options: any number, for git reads them (`--skip=NaN` is 0 to it).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct GitLogOptions {
    pub skip: Option<f64>,
    /// 50 unless positive.
    pub limit: Option<f64>,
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
    /// One mutation at a time per repository (canonical cwd). Git protects individual files with lockfiles, but concurrent fetches can both
    /// read the same old ref and then race its compare-and-swap update. Keeping this in the shared daemon service serializes
    /// mutations across transports, browser tabs, and clients.
    mutations: KeyedQueue,
    /// `path_to_top` of the watched projects, whose polls would otherwise each ask git for it.
    paths_to_top: RefCell<IndexMap<String, String>>,
    runner: GitRunner,
    route: Option<GitRouteResolver>,
}

/// What one git wrote and ended with.
struct GitOutput {
    stdout: String,
    stderr: String,
    /// 0 when it succeeded, or was stopped at its `max_buffer`.
    code: i64,
    overflowed: bool,
}

#[derive(Clone, Copy, Default)]
struct ExecOptions {
    timeout: Option<i64>,
    allow_fail: bool,
    remote: bool,
    max_buffer: Option<usize>,
}
const ALLOW_FAIL: ExecOptions = ExecOptions { timeout: None, allow_fail: true, remote: false, max_buffer: None };
const REMOTE: ExecOptions = ExecOptions { timeout: Some(60_000), allow_fail: false, remote: true, max_buffer: None };

fn strings(args: &[&str]) -> Vec<String> {
    args.iter().map(|arg| (*arg).to_owned()).collect()
}

/// `path` as a pathspec for exactly that file or folder: `[id].tsx` is a name, not a glob, and with `top` in `magic` it starts at the
/// repo's top directory (as `status` lists paths), whatever folder git runs in. "" stays "": git refuses it, while the magic alone
/// would match the whole tree.
fn pathspec(path: &str, magic: &str) -> String {
    if path.is_empty() { String::new() } else { format!(":({magic}){path}") }
}

/// [`pathspec`] of each path `status` listed.
fn pathspecs(paths: impl IntoIterator<Item = impl AsRef<str>>) -> impl Iterator<Item = String> {
    paths.into_iter().map(|path| pathspec(path.as_ref(), "top,literal"))
}

fn done(output: &GitOutput) -> GitOpResult {
    GitOpResult { ok: true, output: combine(&[&output.stdout, &output.stderr]) }
}

impl GitService {
    // boxes: the box route for `cwd`, or `None` for this host. A box that cannot be reached is a GitError with the registry's status
    // (409 BOX_NOT_READY), so the git panel can say so.
    async fn route_for(&self, cwd: &str) -> Result<Option<GitExecRoute>> {
        let Some(route) = &self.route else { return Ok(None) };
        route(cwd.to_owned()).await.map_err(|error| {
            let number = |key| error.prop(key).and_then(Value::as_i64);
            let status = number("status").or_else(|| number("statusCode")).unwrap_or(409);
            GitError::with_code(status, error.message(), error.code().unwrap_or("BOX_NOT_READY")).into()
        })
    }

    /// Run `git` in `cwd` with HOME pinned. On a non-zero exit: with `allow_fail` its output and code (needed for `git log` in a repo
    /// with no commits); otherwise a [`GitError`] 500 preferring stderr.
    ///
    /// `max_buffer` makes a read CAPPED rather than fallible: once git has written that much, it is killed and we resolve with what
    /// arrived and `overflowed: true`, so an arbitrarily large output never has to fit in memory, and the caller decides what "cut"
    /// means.
    async fn exec(&self, cwd: &str, args: Vec<String>, opts: ExecOptions) -> Result<GitOutput> {
        // boxes: a box repo's git runs in the box, never with the host's env.
        let route = self.route_for(cwd).await?;
        let mut env = Env::default();
        if route.is_none() {
            env = rt::env::all();
            env.insert("HOME".to_owned(), self.home.clone());
        }
        // `status` locks the index to note down what it learned: on the 2 s poll, a commit an agent or the user makes meanwhile would fail
        // on that lock.
        env.insert("GIT_OPTIONAL_LOCKS".to_owned(), "0".to_owned());
        // Remote ops must never block on an interactive credential/host prompt.
        if opts.remote {
            env.insert("GIT_TERMINAL_PROMPT".to_owned(), "0".to_owned());
        }
        let mut argv = git_safety_args(&args, route.is_none());
        argv.extend(args);
        let runner = route.map_or_else(|| self.runner.clone(), |route| route.runner);
        let options = GitRunOptions { cwd: cwd.to_owned(), env, max_buffer: opts.max_buffer.unwrap_or(64 * 1024 * 1024), timeout: opts.timeout };
        let error = match runner("git".to_owned(), argv, options).await {
            Ok(ExecOutput { stdout, stderr }) => return Ok(GitOutput { stdout, stderr, code: 0, overflowed: false }),
            Err(error) => error,
        };
        let text = |key| error.prop(key).and_then(Value::as_str).unwrap_or_default().to_owned();
        if opts.max_buffer.is_some() && error.code() == Some("ERR_CHILD_PROCESS_STDIO_MAXBUFFER") {
            return Ok(GitOutput { stdout: text("stdout"), stderr: text("stderr"), code: 0, overflowed: true });
        }
        if opts.allow_fail {
            // A system code (`ENOENT`) is not zero either.
            let code = error.prop("code").and_then(Value::as_i64).unwrap_or(1);
            return Ok(GitOutput { stdout: text("stdout"), stderr: text("stderr"), code, overflowed: false });
        }
        Err(GitError::new(500, err_text(&error, 500)).into())
    }

    /// One queued mutation that is one git command.
    async fn mutate_with(self: &Rc<Self>, cwd: &str, args: Vec<String>, opts: ExecOptions) -> Result<GitOpResult> {
        let (this, dir) = (self.clone(), cwd.to_owned());
        self.mutations.run(cwd, async move { this.exec(&dir, args, opts).await.map(|output| done(&output)) }).await
    }

    /// Fetch every remote while already inside this repository's mutation queue.
    async fn fetch_all(&self, cwd: &str) -> Result<GitOutput> {
        self.exec(cwd, strings(&["fetch", "--all", "--prune"]), REMOTE).await
    }

    /// The path `file` was renamed or copied from in what the diff `command` compares.
    async fn came_from(&self, cwd: &str, command: &[String], file: &str, in_project: bool) -> Result<Option<String>> {
        let relative: &[&str] = if in_project { &["--relative"] } else { &[] };
        let args = [command, &strings(&["--name-status", "-z"]), &strings(relative)].concat();
        let names = self.exec(cwd, args, ExecOptions::default()).await?.stdout;
        let entry = parse_name_status_z(&names).into_iter().find(|entry| entry.old_path.is_some() && entry.path == file);
        Ok(entry.and_then(|entry| entry.old_path).map(str::to_owned))
    }

    /// The way up from `cwd` to the repo's top directory ("../"), "" when `cwd` is that directory.
    async fn path_to_top(&self, cwd: &str) -> Result<String> {
        let read = self.exec(cwd, strings(&["rev-parse", "--show-cdup"]), ALLOW_FAIL).await?;
        Ok(if read.code == 0 { str16::trim(&read.stdout).to_owned() } else { String::new() })
    }

    /// The way down from the repo's top directory to `cwd` ("site/"), "" when `cwd` is that directory.
    async fn path_from_top(&self, cwd: &str) -> Result<String> {
        let prefix = self.exec(cwd, strings(&["rev-parse", "--show-prefix"]), ExecOptions::default()).await?.stdout;
        Ok(prefix.strip_suffix('\n').unwrap_or(&prefix).to_owned())
    }

    /// True when the file `spec` names is untracked ("??") according to a path-scoped status read.
    async fn is_untracked(&self, cwd: &str, spec: &str) -> Result<bool> {
        let status = self.exec(cwd, strings(&["status", "--porcelain=v1", "-z", "--", spec]), ALLOW_FAIL).await?;
        Ok(status.code == 0 && nul_records(&status.stdout).iter().any(|record| record.starts_with("??")))
    }

    /// The empty tree's id in this repo's object format (SHA-1 or SHA-256): what an unborn HEAD is diffed against. git resolves the
    /// empty tree without it being stored; the SHA-1 constant is the fallback if `hash-object` fails.
    async fn empty_tree(&self, cwd: &str) -> Result<String> {
        let hashed = self.exec(cwd, strings(&["hash-object", "-t", "tree", "/dev/null"]), ALLOW_FAIL).await?;
        let id = str16::trim(&hashed.stdout);
        let known = hashed.code == 0 && rt::re!(r"^(?:[0-9a-f]{40}|[0-9a-f]{64})$").test(id);
        Ok(if known { id } else { EMPTY_TREE_SHA1 }.to_owned())
    }

    /// Run one stash op against `stash@{index}`. The ref is built here from a validated integer rather than accepted from the client,
    /// so no caller can name an arbitrary revision through this route.
    ///
    /// An index alone is NOT a safe handle: `stash@{n}` addresses a position in a list any other client (or a terminal) may have pushed
    /// onto or dropped from since this client read it, and a Drop against the shifted list destroys the wrong, unrecoverable, stash.
    /// So the caller must also send the `sha` it saw; inside the mutation queue we re-resolve the ref and refuse with 409 unless it
    /// still names that exact commit. The UI re-reads the list on 409.
    async fn stash_op(self: &Rc<Self>, cwd: &str, verb: &'static str, index: i64, sha: &str) -> Result<GitOpResult> {
        if index < 0 {
            return Err(GitError::new(400, "A stash index is required.").into());
        }
        let wanted = str16::trim(sha).to_owned();
        if wanted.is_empty() {
            return Err(GitError::new(400, "A stash sha is required.").into());
        }
        let (this, dir) = (self.clone(), cwd.to_owned());
        self.mutations.run(cwd, async move {
            let r#ref = format!("stash@{{{index}}}");
            let resolved = this.exec(&dir, strings(&["rev-parse", "--verify", "--quiet", &format!("{ref}^{{commit}}")]), ALLOW_FAIL).await?;
            if resolved.code != 0 || str16::trim(&resolved.stdout) != wanted {
                return Err(GitError::new(409, "The stash list changed on disk. Refresh and try again.").into());
            }
            this.exec(&dir, strings(&["stash", verb, &r#ref]), ExecOptions::default()).await.map(|output| done(&output))
        })
        .await
    }

    /// `new GitService()`: every repo on this host.
    pub fn new() -> Rc<Self> {
        Self::with_options(GitServiceOptions::default())
    }

    /// `new GitService({ runner, route })`.
    pub fn with_options(options: GitServiceOptions) -> Rc<Self> {
        Rc::new(Self {
            home: rt::env::get("HOME").unwrap_or_else(rt::os::homedir),
            mutations: KeyedQueue::default(),
            paths_to_top: RefCell::default(),
            runner: options.runner.unwrap_or_else(host_runner),
            route: options.route,
        })
    }

    // Read

    /// True iff `cwd` is inside a git work tree.
    pub async fn is_repo(&self, cwd: &str) -> Result<bool> {
        let inside = self.exec(cwd, strings(&["rev-parse", "--is-inside-work-tree"]), ALLOW_FAIL).await?;
        Ok(inside.code == 0 && str16::trim(&inside.stdout) == "true")
    }

    /// Working-tree + index status via `git status --porcelain=v2 --branch -z`. `is_repo: false` (never an error) for a non-repo dir so
    /// the route can 200 the UI's empty state.
    pub async fn status(&self, cwd: &str) -> Result<GitStatusResponse> {
        // Status already proves this is a work tree. Avoid a second git process on
        // every successful read (including each watched project's polling loop).
        let stdout = match self.exec(cwd, strings(&["status", "--porcelain=v2", "--branch", "-z"]), ExecOptions::default()).await {
            Ok(output) => output.stdout,
            Err(error) => {
                // Keep the empty state for non-repositories and bare repositories, while
                // retaining a failed status's original error for a valid work tree. Box
                // routing errors must propagate without another attempt to contact it.
                let git_failed = error.downcast_ref::<GitError>().is_some_and(|error| error.status == 500 && error.code.as_ref().is_none_or(String::is_empty));
                if !git_failed || self.is_repo(cwd).await? {
                    return Err(error);
                }
                return Ok(GitStatusResponse::default());
            }
        };

        let mut status = GitStatusResponse { is_repo: true, ..GitStatusResponse::default() };
        let files = &mut status.files;

        // -z makes every record NUL-terminated; rename/copy ("2") records are
        // followed by a SEPARATE NUL field holding the original path, so we consume
        // fields with an iterator rather than a plain split-loop.
        let mut fields = stdout.split('\0');
        while let Some(record) = fields.next() {
            if let Some(header) = record.strip_prefix("# ") {
                if let Some(name) = header.strip_prefix("branch.head ") {
                    if name == "(detached)" {
                        status.detached = true;
                        status.branch = None;
                    } else {
                        status.branch = Some(name.to_owned());
                    }
                } else if let Some(upstream) = header.strip_prefix("branch.upstream ") {
                    status.upstream = Some(upstream.to_owned()).filter(|upstream| !upstream.is_empty());
                } else if let Some(counts) = header.strip_prefix("branch.ab ") {
                    // "+<ahead> -<behind>"
                    if let Some(found) = rt::re!(r"\+(-?\d+)\s+-(-?\d+)").exec(counts) {
                        status.ahead = count(found.str(1));
                        status.behind = count(found.str(2));
                    }
                }
            } else if let Some(path) = record.strip_prefix("? ") {
                files.push(GitFileChange { path: path.to_owned(), status: GitFileStatus::Untracked, staged: false, unstaged: true, old_path: None });
            } else if record.starts_with("1 ") {
                // "1 <XY> <sub> <mH> <mI> <mW> <hH> <hI> <path>": 8 space tokens (incl.
                // the "1") precede the path, which may itself contain spaces.
                files.push(to_change(after_tokens(record, 8), record, None));
            } else if record.starts_with("2 ") {
                // "2 <XY> … <Xscore> <path>": 9 tokens (incl. the "2" and the rename
                // score, e.g. R100) precede the new path; the NEXT NUL field is the
                // original path.
                files.push(to_change(after_tokens(record, 9), record, fields.next()));
            } else if record.starts_with("u ") {
                // Unmerged: "u <xy> <sub> <m1> <m2> <m3> <mW> <h1> <h2> <h3> <path>":
                // 10 tokens precede the path; always a conflict.
                let path = after_tokens(record, 10).to_owned();
                files.push(GitFileChange { path, status: GitFileStatus::Conflicted, staged: false, unstaged: true, old_path: None });
            }
        }

        // boxes: a box repo's FETCH_HEAD is in the box.
        let fetched = match self.route_for(cwd).await? {
            Some(route) => (route.mtime)(route.fs.join(&route.fs.join(cwd, ".git"), "FETCH_HEAD")).await,
            None => host_mtime(&path::join(&[cwd, ".git", "FETCH_HEAD"])).await,
        };
        // Never fetched (or .git is a file/worktree): left `None`.
        status.last_fetched = fetched.ok();
        Ok(status)
    }

    /// [`Self::status`] with its paths relative to `cwd`, "../" for a file outside it.
    pub async fn status_in_project(&self, cwd: &str) -> Result<GitStatusResponse> {
        let mut status = self.status(cwd).await?;
        if !status.files.is_empty() {
            let prefix = self.path_from_top(cwd).await?;
            for file in &mut status.files {
                file.path = below_top(&prefix, &file.path);
                file.old_path = file.old_path.as_deref().map(|path| below_top(&prefix, path));
            }
        }
        Ok(status)
    }

    /// Unified diff for a single file. `commit` → that commit's diff; `staged` → the index diff; otherwise the working-tree diff, except
    /// for an untracked file, which git has nothing to diff against and would render as "no changes". Those get a SYNTHESIZED new-file
    /// patch built from the file's own bytes, so the viewer shows every line as an addition exactly like a staged add. (`git diff
    /// --no-index -- /dev/null <file>` produces something similar but needs a platform-specific null device and mislabels the `a/`
    /// side.) `file` is relative to the repo's top directory, as `status` lists it, or with `in_project` to `cwd`.
    /// A renamed or copied file is compared with the file it came from: git pairs the two only when it is asked for both.
    pub async fn diff(&self, cwd: &str, file: &str, opts: GitDiffOptions) -> Result<GitDiffResponse> {
        let magic = if opts.in_project { "literal" } else { "top,literal" };
        let spec = &pathspec(file, magic);
        let commit = opts.commit.as_deref().filter(|commit| !commit.is_empty());
        let mut command = strings(TOP_RELATIVE);
        command.extend(match commit {
            Some(commit) => strings(&["show", FIRST_PARENT[0], FIRST_PARENT[1], "--no-color", "--format=", commit]),
            None => strings(&["diff", "--no-color"]),
        });
        if commit.is_none() && opts.staged {
            command.push("--staged".to_owned());
        }
        let mut diff = self.exec(cwd, [&command[..], &strings(&["--", spec])].concat(), ExecOptions::default()).await?.stdout;
        if diff.split('\n').any(|line| line.starts_with("new file mode "))
            && let Some(old_path) = self.came_from(cwd, &command, file, opts.in_project).await?
        {
            let old_spec = pathspec(&old_path, magic);
            let both = self.exec(cwd, [&command[..], &strings(&["--", &old_spec, spec])].concat(), ExecOptions::default()).await?.stdout;
            diff = paired_section(&both).map_or(diff, str::to_owned);
        }
        // Empty is the only case that can be an untracked file, so the extra
        // status read never runs for the common (modified) path.
        if commit.is_none() && !opts.staged && diff.is_empty() && self.is_untracked(cwd, spec).await? {
            let base = if opts.in_project { String::new() } else { self.path_to_top(cwd).await? };
            // boxes: the untracked file is read on the machine that holds the repo.
            let fs = self.route_for(cwd).await?.map_or_else(|| Rc::new(HostUntrackedFs) as Rc<dyn UntrackedFs>, |route| route.fs);
            return Ok(untracked_diff(cwd, &base, file, &*fs).await);
        }
        Ok(GitDiffResponse { binary: is_binary_diff(&diff), diff })
    }

    /// The project's uncommitted changes as ONE patch (a saved prompt's `{diff}`), plus the untracked files a patch cannot carry.
    /// `is_repo: false` (never an error) for a non-repo dir, like `status`.
    ///
    /// - The patch is the working tree against HEAD, staged and unstaged together (`git diff HEAD`). Before the first commit HEAD does
    ///   not resolve, so it is the working tree against the EMPTY tree: every tracked file whole, as the first commit would add it.
    ///   `--no-ext-diff --no-textconv` keep the user's diff drivers out of it (a patch, not a rendering), `WORKING_DIFF_CONFIG`
    ///   their quoting and prefix settings, and `TOP_RELATIVE` their relative paths.
    /// - Both reads are scoped to the project dir (`-- .`). That is the whole repo when the project is the repo root; when it is not (a
    ///   project inside a larger checkout, a home directory under version control), nothing from outside the project reaches the
    ///   prompt. Paths stay repo-relative.
    /// - The patch is cut at the last line boundary within `max_bytes` UTF-8 bytes, and git is stopped once it has written enough, so a
    ///   huge diff costs a bounded read. `untracked` holds at most `WORKING_DIFF_UNTRACKED_MAX` paths.
    pub async fn working_diff(&self, cwd: &str, max_bytes: i64) -> Result<GitWorkingDiffResponse> {
        if !self.is_repo(cwd).await? {
            return Ok(GitWorkingDiffResponse::default());
        }
        let cap = working_diff_max_bytes(max_bytes);
        let head = self.exec(cwd, strings(&["rev-parse", "--verify", "--quiet", "HEAD^{commit}"]), ALLOW_FAIL).await?;
        let base = if head.code == 0 { "HEAD".to_owned() } else { self.empty_tree(cwd).await? };
        let mut patch = strings(TOP_RELATIVE);
        patch.extend(strings(WORKING_DIFF_CONFIG));
        patch.extend(strings(&["diff", "--no-color", "--no-ext-diff", "--no-textconv", &base, "--", "."]));
        // One byte past the cap tells a cut patch from one that fits exactly. The
        // floor is for stderr, which gets the same allowance: a warning must not
        // be what stops git under a tiny cap.
        let patch_bytes = cap.max(GIT_WORKING_DIFF_DEFAULT_MAX_BYTES) as usize + 1;
        let (patch, others) = rt::promise::finish2(
            self.exec(cwd, patch, ExecOptions { max_buffer: Some(patch_bytes), ..ExecOptions::default() }),
            self.exec(
                cwd,
                strings(&["ls-files", "--others", "--exclude-standard", "-z", "--full-name", "--", "."]),
                ExecOptions { max_buffer: Some(UNTRACKED_LIST_READ_BYTES), ..ExecOptions::default() },
            ),
        )
        .await?;
        let (diff, truncated) = cut_at_line_boundary(patch.stdout, cap as usize, patch.overflowed);
        // The last NUL field is the empty tail after the final terminator or, when
        // the read was cut, a partial path. Dropped either way.
        let mut untracked: Vec<&str> = others.stdout.split('\0').collect();
        untracked.pop();
        let untracked = untracked.into_iter().filter(|path| !path.is_empty()).take(WORKING_DIFF_UNTRACKED_MAX).map(str::to_owned).collect();
        Ok(GitWorkingDiffResponse { is_repo: true, diff, truncated, untracked })
    }

    /// [`Self::working_diff`] with its `untracked` paths relative to `cwd`; the patch names files from the repo's top directory.
    pub async fn working_diff_in_project(&self, cwd: &str, max_bytes: i64) -> Result<GitWorkingDiffResponse> {
        let mut diff = self.working_diff(cwd, max_bytes).await?;
        if !diff.untracked.is_empty() {
            let prefix = self.path_from_top(cwd).await?;
            for path in &mut diff.untracked {
                *path = below_top(&prefix, path);
            }
        }
        Ok(diff)
    }

    /// Commit log (newest first); empty for a repo with no commits.
    pub async fn log(&self, cwd: &str, opts: GitLogOptions) -> Result<Vec<GitLogEntry>> {
        let limit = opts.limit.filter(|limit| *limit > 0.0).unwrap_or(50.0);
        // Fields are joined by US (\x1f) and records by NUL; %D carries ref decorations.
        let args = strings(&[
            "log",
            "--no-color",
            "-z",
            "--pretty=format:%H%x1f%h%x1f%P%x1f%an%x1f%ae%x1f%aI%x1f%D%x1f%s%x1f%b",
            &format!("--skip={}", num::to_string(opts.skip.unwrap_or(0.0))),
            "-n",
            &num::to_string(limit),
        ]);
        // An empty repo (no commits) makes `git log` exit non-zero.
        let stdout = self.exec(cwd, args, ALLOW_FAIL).await?.stdout;
        let entry = |record: &str| {
            let mut fields = record.split('\x1f');
            let mut next = || fields.next().unwrap_or_default().to_owned();
            let (sha, short_sha, parents, author_name, author_email, date) = (next(), next(), next(), next(), next(), next());
            let (decoration, subject, body) = (next(), next(), next());
            GitLogEntry {
                sha,
                short_sha,
                parents: parents.split(' ').filter(|parent| !parent.is_empty()).map(str::to_owned).collect(),
                subject,
                body,
                author_name,
                author_email,
                date,
                refs: parse_refs(&decoration),
            }
        };
        Ok(stdout.split('\0').filter(|record| !record.is_empty()).map(entry).collect())
    }

    /// Full detail for one commit: metadata plus its changed files with additions/deletions (from --numstat) and status letters (from
    /// --name-status), merged by path. The name-status pass is authoritative for `path`/`old_path`/`status` (its rename form is clean
    /// `R<score>\t<old>\t<new>`, whereas numstat renders renames as `old => new` / `a/{b => c}/d`). A merge is read
    /// against its first parent (`FIRST_PARENT`). A blank `sha` is a 400.
    pub async fn commit_detail(&self, cwd: &str, sha: &str) -> Result<GitCommitDetail> {
        if str16::trim(sha).is_empty() {
            return Err(GitError::new(400, "A commit SHA is required.").into());
        }
        let format = "--format=%H%x1f%h%x1f%an%x1f%ae%x1f%aI%x1f%s%x1f%b";
        let meta = self.exec(cwd, strings(&["show", "-s", "--no-color", format, sha]), ExecOptions::default()).await?.stdout;

        // name-status: authoritative path/oldPath/status, keyed by the new path.
        // `-z` is not optional here: the plain form C-quotes any path with unicode
        // or spaces (`"new n\303\244me.txt"`), and that quoted string then fails as
        // the pathspec the UI sends back to /api/git/diff.
        let listing = |format| [strings(TOP_RELATIVE), strings(&["show", FIRST_PARENT[0], FIRST_PARENT[1], "--no-color", format, "-z", "--format=", sha])].concat();
        let names = self.exec(cwd, listing("--name-status"), ExecOptions::default()).await?.stdout;
        let mut by_path: IndexMap<String, GitCommitFile> = IndexMap::new();
        let mut order: Vec<String> = Vec::new();
        for PathEntry { status, path, old_path } in parse_name_status_z(&names) {
            if path.is_empty() {
                continue;
            }
            let file = GitCommitFile {
                path: path.to_owned(),
                old_path: old_path.map(str::to_owned),
                status: map_status_letter(status.chars().next()),
                ..GitCommitFile::default()
            };
            by_path.insert(path.to_owned(), file);
            order.push(path.to_owned());
        }

        // numstat: additions/deletions, matched onto the name-status entries.
        let stats = self.exec(cwd, listing("--numstat"), ExecOptions::default()).await?.stdout;
        for NumstatEntry { additions, deletions, path } in parse_numstat_z(&stats) {
            if path.is_empty() {
                continue;
            }
            let binary = additions == "-" && deletions == "-";
            let entry = by_path.entry(path.to_owned()).or_insert_with(|| {
                // numstat saw a file name-status didn't (shouldn't happen, but stay safe).
                order.push(path.to_owned());
                GitCommitFile { path: path.to_owned(), status: GitFileStatus::Modified, ..GitCommitFile::default() }
            });
            entry.additions = if binary { 0 } else { count(additions) };
            entry.deletions = if binary { 0 } else { count(deletions) };
            entry.binary = binary;
        }

        let mut fields = meta.split('\x1f');
        let mut next = || fields.next().unwrap_or_default().to_owned();
        let (sha, short_sha, author_name, author_email, date, subject, body) = (next(), next(), next(), next(), next(), next(), next());
        let files = order.iter().filter_map(|path| by_path.get(path).cloned()).collect();
        Ok(GitCommitDetail { sha, short_sha, subject, body, author_name, author_email, date, files })
    }

    /// Local branches (with upstream + current flag) and remote-tracking branches.
    pub async fn branches(&self, cwd: &str) -> Result<GitBranchesResponse> {
        // NOTE: `git for-each-ref --format` does NOT expand `%xNN` hex escapes (that's
        // a `git log --pretty` feature), so fields are separated by a literal TAB:
        // safe because git ref names cannot contain whitespace.
        let format = "--format=%(refname:short)\t%(upstream:short)\t%(HEAD)\t%(upstream:track)";
        let heads = self.exec(cwd, strings(&["for-each-ref", format, "refs/heads"]), ExecOptions::default()).await?.stdout;
        let mut local = Vec::new();
        let mut current = None;
        for line in heads.split('\n') {
            if str16::trim(line).is_empty() {
                continue;
            }
            let mut fields = line.split('\t');
            let mut next = || fields.next().unwrap_or_default();
            let (name, upstream, head, track) = (next(), next(), next(), next());
            if name.is_empty() {
                continue;
            }
            let is_current = head == "*";
            if is_current {
                current = Some(name.to_owned());
            }
            let (ahead, behind) = parse_track(track);
            let upstream = (!upstream.is_empty()).then(|| upstream.to_owned());
            local.push(GitBranch { name: name.to_owned(), current: is_current, upstream, ahead, behind });
        }

        // Use the FULL refname: a remote's symbolic HEAD short-names to just the
        // remote (e.g. "origin"), so it cannot be filtered out by short name.
        let remotes = self.exec(cwd, strings(&["for-each-ref", "--format=%(refname)", "refs/remotes"]), ExecOptions::default()).await?.stdout;
        let remote = remotes
            .split('\n')
            .map(str16::trim)
            .filter(|name| !name.is_empty() && !name.ends_with("/HEAD"))
            .map(|name| name.strip_prefix("refs/remotes/").unwrap_or(name).to_owned())
            .collect();

        Ok(GitBranchesResponse { current, local, remote })
    }

    /// The fetch URL of `remote` (`origin` when `None`), or `None` when the dir is no repo, the remote does not exist or its name is not
    /// a plain remote name. Credentials are removed ([`strip_url_credentials`]: an http(s) URL loses its whole userinfo, since a token
    /// can be the user: `https://tok@h/…` → `https://h/…`): the URL feeds trigger payloads and cards, and the account's own transport
    /// authenticates reads of it.
    pub async fn remote_url(&self, cwd: &str, remote: Option<&str>) -> Result<Option<String>> {
        let remote = remote.unwrap_or("origin");
        if !rt::re!(r"^[A-Za-z0-9._][A-Za-z0-9._/-]*$").test(remote) {
            return Ok(None);
        }
        let read = self.exec(cwd, strings(&["remote", "get-url", remote]), ALLOW_FAIL).await?;
        let url = str16::trim(str16::trim(&read.stdout).split('\n').next().unwrap_or_default());
        Ok((read.code == 0 && !url.is_empty()).then(|| strip_url_credentials(url)))
    }

    /// The work tree's top-level directory as git prints it, or `None` (not inside a work tree).
    pub async fn top_level(&self, cwd: &str) -> Result<Option<String>> {
        let read = self.exec(cwd, strings(&["rev-parse", "--show-toplevel"]), ALLOW_FAIL).await?;
        let top = str16::trim(&read.stdout);
        Ok((read.code == 0 && !top.is_empty()).then(|| top.to_owned()))
    }

    /// The checked-out branch's short name, or `None` (detached HEAD, no repo).
    pub async fn current_branch(&self, cwd: &str) -> Result<Option<String>> {
        let read = self.exec(cwd, strings(&["symbolic-ref", "--quiet", "--short", "HEAD"]), ALLOW_FAIL).await?;
        let branch = str16::trim(&read.stdout);
        Ok((read.code == 0 && !branch.is_empty()).then(|| branch.to_owned()))
    }

    // Mutations

    /// Stage files, named as `status` lists them (or everything when `files` is empty).
    pub async fn stage(self: &Rc<Self>, cwd: &str, files: &[String]) -> Result<GitOpResult> {
        let mut args = strings(if files.is_empty() { &["add", "-A"] } else { &["add", "--"] });
        args.extend(pathspecs(files));
        self.mutate_with(cwd, args, ExecOptions::default()).await
    }

    /// Unstage files, named as `status` lists them (or the whole index when `files` is empty).
    pub async fn unstage(self: &Rc<Self>, cwd: &str, files: &[String]) -> Result<GitOpResult> {
        // Naming no commit: HEAD does not resolve before the first one.
        let mut args = strings(&["reset", "-q", "--"]);
        args.extend(pathspecs(files));
        self.mutate_with(cwd, args, ExecOptions::default()).await
    }

    /// Commit the staged changes. Rejects a blank summary (400). A non-blank description becomes a second `-m`. Author identity is left
    /// to the ambient / includeIf config (no author flags).
    pub async fn commit(self: &Rc<Self>, cwd: &str, summary: &str, description: Option<&str>) -> Result<GitOpResult> {
        let trimmed = str16::trim(summary);
        if trimmed.is_empty() {
            return Err(GitError::new(400, "A commit summary is required.").into());
        }
        let mut args = strings(&["commit", "-m", trimmed]);
        if let Some(description) = description.filter(|description| !str16::trim(description).is_empty()) {
            args.extend(strings(&["-m", description]));
        }
        self.mutate_with(cwd, args, ExecOptions::default()).await
    }

    /// Discard the given files, named as `status` lists them, back to HEAD (400 when none). Destructive (gated by a client confirm).
    ///
    /// The paths MUST be split by trackedness first: `git restore` refuses a pathspec it doesn't know and aborts the ENTIRE invocation,
    /// so one untracked path in the list silently left every tracked file in the list unmodified (while the follow-up `clean` still
    /// deleted the untracked one). Tracked paths go through `restore --staged --worktree` (index AND worktree, so a staged add is
    /// unstaged and removed, matching GitHub Desktop), or before the first commit, where every one of them is a staged add, `reset`
    /// and `clean -fx`, which like `restore` leave a repository of its own (a submodule) on disk; untracked paths through `clean -fd`.
    /// Either list may be empty; a path git doesn't report at all is already clean and is skipped.
    ///
    /// The status read is deliberately UNSCOPED and filtered here rather than run with the paths as a pathspec: rename detection is
    /// pathspec-limited, so `status -- moved.txt` reports a plain `A moved.txt` and hides that `kept.txt` is staged-deleted as its
    /// other half. Restoring only the new path then leaves the original deleted. Reading the whole status keeps the `R` record (new
    /// path + original) intact. A copy's original is a file of its own, and keeps its changes.
    ///
    /// A git that fails (an `index.lock` held by another git) is an error: the files are still changed.
    pub async fn discard(self: &Rc<Self>, cwd: &str, files: &[String]) -> Result<GitOpResult> {
        if files.is_empty() {
            return Err(GitError::new(400, "No files to discard.").into());
        }
        // A requested path matches an entry by equality or as its parent directory
        // (the UI sends file paths, but a pathspec may name a folder).
        let wanted: Vec<String> = files.iter().map(|file| file.trim_end_matches('/').to_owned()).collect();
        let requested = move |path: &str| wanted.iter().any(|want| path == want || path.starts_with(&format!("{want}/")));
        let (this, dir) = (self.clone(), cwd.to_owned());
        self.mutations.run(cwd, async move {
            let stdout = this.exec(&dir, strings(&["status", "--porcelain=v1", "--branch", "-z"]), ExecOptions::default()).await?.stdout;
            // git's own word for it: a HEAD that merely failed to resolve must not lead to files being cleaned away.
            let before_first_commit = stdout.starts_with("## No commits yet on ");

            let mut tracked: IndexSet<&str> = IndexSet::new();
            let mut untracked: Vec<&str> = Vec::new();
            for entry in parse_status_z(&stdout) {
                // The branch header.
                if entry.status == "##" {
                    continue;
                }
                let renamed_from = entry.old_path.filter(|_| entry.status.contains('R'));
                // Either half of a rename may be the one the caller named.
                if !requested(entry.path) && !renamed_from.is_some_and(&requested) {
                    continue;
                }
                if entry.status.starts_with('?') {
                    untracked.push(entry.path);
                    continue;
                }
                tracked.insert(entry.path);
                tracked.extend(renamed_from);
            }

            let mut outputs: Vec<String> = Vec::new();
            if !tracked.is_empty() {
                let commands: &[&[&str]] =
                    if before_first_commit { &[&["reset", "-q", "--"], &["clean", "-fx", "--"]] } else { &[&["restore", "--staged", "--worktree", "--"]] };
                let specs: Vec<String> = pathspecs(tracked).collect();
                for command in commands {
                    let restored = this.exec(&dir, [strings(command), specs.clone()].concat(), ExecOptions::default()).await?;
                    outputs.extend([restored.stdout, restored.stderr]);
                }
            }
            if !untracked.is_empty() {
                let mut args = strings(&["clean", "-fd", "--"]);
                args.extend(pathspecs(untracked));
                let clean = this.exec(&dir, args, ExecOptions::default()).await?;
                outputs.extend([clean.stdout, clean.stderr]);
            }
            Ok(GitOpResult { ok: true, output: combine(&outputs.iter().map(String::as_str).collect::<Vec<_>>()) })
        })
        .await
    }

    // Stashes

    /// `git stash list`, newest first; empty for a non-repo dir.
    pub async fn stash_list(&self, cwd: &str) -> Result<Vec<GitStashEntry>> {
        if !self.is_repo(cwd).await? {
            return Ok(Vec::new());
        }
        // Fields are US-separated and records RS-separated (git emits a newline after each record, which the trim drops): `%gs` is
        // free-form text, so a tab/newline split would mis-slice it.
        let args = strings(&["stash", "list", "--no-color", "--format=%H%x1f%gs%x1f%aI%x1e"]);
        let stdout = self.exec(cwd, args, ALLOW_FAIL).await?.stdout;
        let entry = |(index, record): (usize, &str)| {
            let mut fields = record.split('\x1f');
            let mut next = || fields.next().unwrap_or_default();
            let (sha, subject, date) = (next(), next(), next());
            let (branch, message) = parse_stash_subject(subject);
            GitStashEntry { index: index as i64, sha: sha.to_owned(), branch: branch.to_owned(), message: message.to_owned(), date: date.to_owned() }
        };
        Ok(stdout.split('\x1e').map(str16::trim).filter(|record| !record.is_empty()).enumerate().map(entry).collect())
    }

    /// Stash the working tree (optionally including untracked files).
    pub async fn stash_create(self: &Rc<Self>, cwd: &str, opts: GitStashCreateOptions) -> Result<GitOpResult> {
        let mut args = strings(&["stash", "push"]);
        if opts.include_untracked {
            args.push("--include-untracked".to_owned());
        }
        let message = str16::trim(opts.message.as_deref().unwrap_or_default());
        if !message.is_empty() {
            args.extend(strings(&["-m", message]));
        }
        self.mutate_with(cwd, args, ExecOptions::default()).await
    }

    /// Apply a stash, keeping it in the list. `index`: a request's value that is no integer is `-1` here, refused like any negative one
    /// (400), as is a blank `sha`; 409 unless `stash@{index}` still names the commit `sha`.
    pub async fn stash_apply(self: &Rc<Self>, cwd: &str, index: i64, sha: &str) -> Result<GitOpResult> {
        self.stash_op(cwd, "apply", index, sha).await
    }

    /// Apply a stash and drop it on success. Arguments: see [`GitService::stash_apply`].
    pub async fn stash_pop(self: &Rc<Self>, cwd: &str, index: i64, sha: &str) -> Result<GitOpResult> {
        self.stash_op(cwd, "pop", index, sha).await
    }

    /// Delete a stash without applying it. Arguments: see [`GitService::stash_apply`].
    pub async fn stash_drop(self: &Rc<Self>, cwd: &str, index: i64, sha: &str) -> Result<GitOpResult> {
        self.stash_op(cwd, "drop", index, sha).await
    }

    /// Fetch all remotes, pruning stale tracking refs.
    pub async fn fetch(self: &Rc<Self>, cwd: &str) -> Result<GitOpResult> {
        let (this, dir) = (self.clone(), cwd.to_owned());
        self.mutations.run(cwd, async move { this.fetch_all(&dir).await.map(|output| done(&output)) }).await
    }

    /// Pull the current branch as two explicit steps in one mutation slot: fetch every remote (pruning stale refs), then merge the
    /// current branch's upstream. Using `merge` after the explicit fetch avoids `git pull` performing a second, redundant fetch. This
    /// pins reconciliation to GitHub-Desktop-style merge: fast-forward when possible, otherwise create a merge commit, never opening an
    /// editor (`--no-edit`). A conflict exits non-zero (→ GitError → the UI's error banner) and remains in the working tree to resolve
    /// and commit.
    pub async fn pull(self: &Rc<Self>, cwd: &str) -> Result<GitOpResult> {
        let (this, dir) = (self.clone(), cwd.to_owned());
        self.mutations.run(cwd, async move {
            let fetched = this.fetch_all(&dir).await?;
            let merged = this.exec(&dir, strings(&["merge", "--no-edit", "@{upstream}"]), ExecOptions::default()).await?;
            Ok(GitOpResult { ok: true, output: combine(&[&fetched.stdout, &fetched.stderr, &merged.stdout, &merged.stderr]) })
        })
        .await
    }

    /// Push the current branch. When there is no upstream git exits non-zero with a helpful message; we surface that stderr rather than
    /// auto-setting upstream.
    pub async fn push(self: &Rc<Self>, cwd: &str) -> Result<GitOpResult> {
        self.mutate_with(cwd, strings(&["push"]), REMOTE).await
    }

    /// Switch branches. Rejects an empty branch (400).
    pub async fn checkout(self: &Rc<Self>, cwd: &str, branch: &str) -> Result<GitOpResult> {
        if str16::trim(branch).is_empty() {
            return Err(GitError::new(400, "A branch name is required.").into());
        }
        self.mutate_with(cwd, strings(&["checkout", branch]), ExecOptions::default()).await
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

/// What makes `git show` print a merge as its changes against the first parent. By default it prints only the files that differ from
/// every parent (for a clean merge: none), and `--numstat` disagrees with `--name-status`. Other commits print the same either way.
const FIRST_PARENT: [&str; 2] = ["-m", "--first-parent"];

/// Paths of a diff from the repo's top directory, as `status` lists them, whatever the user's `diff.relative` says.
const TOP_RELATIVE: &[&str] = &["-c", "diff.relative=false"];

/// The empty tree's SHA-1 id.
const EMPTY_TREE_SHA1: &str = "4b825dc642cb6eb9a060e54bf8d69288fbee4904";

/// `-c` pins for `working_diff`'s patch, so the daemon user's own git config cannot reshape what a prompt receives: paths never
/// C-quoted (`core.quotePath` would escape every non-ASCII name), the standard `a/`/`b/` prefixes (`diff.noprefix`,
/// `diff.mnemonicPrefix`, and git ≥ 2.45's `diff.srcPrefix`/`diff.dstPrefix`; an older git ignores a key it does not know).
const WORKING_DIFF_CONFIG: &[&str] = &[
    "-c",
    "core.quotePath=false",
    "-c",
    "diff.noprefix=false",
    "-c",
    "diff.mnemonicPrefix=false",
    "-c",
    "diff.srcPrefix=a/",
    "-c",
    "diff.dstPrefix=b/",
];

/// Subcommands whose hooks are part of what the user asked for (a commit runs its pre-commit hook, a push its pre-push hook, …).
/// Every other git the daemon runs (the git panel's status polling, diffs, logs, branch lists) is a read.
const HOOKED_COMMANDS: &[&str] = &["add", "checkout", "clean", "commit", "fetch", "merge", "push", "reset", "restore", "stash"];

/// The subcommand of an argv (after any leading `-c <key=value>` pairs), and its first argument.
fn subcommand_of(args: &[String]) -> (&str, Option<&str>) {
    let mut index = 0;
    while args.get(index).is_some_and(|arg| arg == "-c") {
        index += 2;
    }
    let at = |index: usize| args.get(index).map(String::as_str);
    (at(index).unwrap_or_default(), at(index + 1))
}

/// The `-c` options in front of every git the daemon runs. A repository's own config must never make a git the daemon starts by
/// itself run a program:
///
/// - `core.fsmonitor=false`, always: a repo-configured fsmonitor is a command that `status`/`diff`/`add` run on every index refresh; on
///   the 2 s git panel poll that would be code execution on this host for whoever could write `.git/config`.
/// - `core.hooksPath=/dev/null` for reads on this host: one that writes a refreshed index fires `post-index-change`;
///   `/dev/null/<hook>` never exists, so no hook runs. Commands the user started (commit, push, …) keep the repo's hooks. A box
///   repo's hooks run in its box, not here.
fn git_safety_args(args: &[String], on_host: bool) -> Vec<String> {
    let mut out = strings(&["-c", "core.fsmonitor=false"]);
    let (command, first) = subcommand_of(args);
    let hooked = HOOKED_COMMANDS.contains(&command) && !(command == "stash" && first == Some("list"));
    if on_host && !hooked {
        out.extend(strings(&["-c", "core.hooksPath=/dev/null"]));
    }
    out
}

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
    let value = match raw.into() {
        MaxBytesInput::Absent => f64::NAN,
        MaxBytesInput::Text(raw) => num::parse_int(raw, 10),
        MaxBytesInput::Number(raw) => raw.trunc(),
    };
    if value.is_nan() {
        return GIT_WORKING_DIFF_DEFAULT_MAX_BYTES;
    }
    value.clamp(1.0, GIT_WORKING_DIFF_MAX_BYTES as f64) as i64
}

/// `text` cut to at most `max_bytes` UTF-8 bytes, at the last line boundary that fits: never mid-line, so never mid-character either
/// (a newline byte is never part of a multi-byte sequence). `cut` says the text was already shortened upstream (a capped read), so its
/// tail may be a partial line even when it now fits.
fn cut_at_line_boundary(mut text: String, max_bytes: usize, cut: bool) -> (String, bool) {
    if !cut && text.len() <= max_bytes {
        return (text, false);
    }
    let window = &text.as_bytes()[..max_bytes.min(text.len())];
    let end = window.iter().rposition(|byte| *byte == b'\n').map_or(0, |end| end + 1);
    text.truncate(end);
    (text, true)
}

/// `path`, relative to the repo's top directory, as named from the directory `prefix` ("site/") below it.
fn below_top(prefix: &str, path: &str) -> String {
    let (mut shared, mut up) = (prefix, String::new());
    while !path.starts_with(shared) {
        let parent = shared.trim_end_matches('/');
        shared = &shared[..parent.rfind('/').map_or(0, |slash| slash + 1)];
        up.push_str("../");
    }
    up.push_str(&path[shared.len()..]);
    if up.is_empty() { "./".to_owned() } else { up }
}

/// Map a git status letter (porcelain XY or name-status) to a [`GitFileStatus`].
fn map_status_letter(letter: Option<char>) -> GitFileStatus {
    match letter {
        Some('U') => GitFileStatus::Conflicted,
        Some('R') => GitFileStatus::Renamed,
        Some('C') => GitFileStatus::Copied,
        Some('A') => GitFileStatus::Added,
        Some('D') => GitFileStatus::Deleted,
        Some('T') => GitFileStatus::Typechange,
        Some('?') => GitFileStatus::Untracked,
        _ => GitFileStatus::Modified,
    }
}

/// Build a [`GitFileChange`] from a porcelain-v2 "XY" pair: X = index (staged) status, Y = worktree (unstaged) status; "." = unchanged
/// on that side. The reported status prefers whichever side is changed (worktree first, since the changes list is
/// working-tree-centric).
fn to_change(path: &str, record: &str, old_path: Option<&str>) -> GitFileChange {
    let mut xy = record.chars().skip(2);
    let (x, y) = (xy.next(), xy.next());
    let staged = x != Some('.');
    let unstaged = y != Some('.');
    GitFileChange {
        path: path.to_owned(),
        status: map_status_letter(if unstaged { y } else { x }),
        staged,
        unstaged,
        old_path: old_path.filter(|old| !old.is_empty()).map(str::to_owned),
    }
}

/// What follows the first `count` space-separated tokens, which may itself contain spaces.
fn after_tokens(record: &str, count: usize) -> &str {
    record.splitn(count + 1, ' ').nth(count).unwrap_or_default()
}

fn count(digits: &str) -> i64 {
    let value = num::parse_int(digits, 10);
    if value.is_nan() { 0 } else { value as i64 }
}

/// Parse `%D` decoration into bare ref names: split on ", ", strip a leading "HEAD -> " (the current branch) and a "tag: " prefix, drop
/// empties.
fn parse_refs(decoration: &str) -> Vec<String> {
    let bare = |r#ref: &str| {
        let name = str16::trim(r#ref);
        let name = name.strip_prefix("HEAD -> ").unwrap_or(name);
        name.strip_prefix("tag: ").unwrap_or(name).to_owned()
    };
    decoration.split(", ").map(bare).filter(|name| !name.is_empty()).collect()
}

// `-z` parsers
//
// Every machine-read git listing goes through `-z`. The plain forms C-quote any path containing spaces, unicode or backslashes
// ("new n\303\244me.txt") and render a rename as one `old => new` string; neither survives a round-trip back to git as a pathspec, which
// is exactly what the UI does with these paths. The cost is that a rename becomes MULTIPLE NUL records, in an order that differs per
// command (see each parser).

/// Split `-z` output on NUL, dropping the trailing empty element the terminator leaves.
fn nul_records(output: &str) -> Vec<&str> {
    let mut records: Vec<&str> = output.split('\0').collect();
    if records.last() == Some(&"") {
        records.pop();
    }
    records
}

struct PathEntry<'a> {
    status: &'a str,
    path: &'a str,
    /// Never "" .
    old_path: Option<&'a str>,
}

/// `git status --porcelain=v1 -z`: `XY <path>` per record, and a rename/copy is followed by a SEPARATE record holding the original path
/// (new-then-old, the opposite of `diff --name-status -z` below). The original path is SURFACED, not just skipped: discarding a rename
/// has to restore both halves, or the old path stays staged-deleted and gone from the worktree.
fn parse_status_z(output: &str) -> Vec<PathEntry<'_>> {
    let mut records = nul_records(output).into_iter();
    let mut entries = Vec::new();
    while let Some(record) = records.next() {
        let (Some(status), Some(path)) = (record.get(..2), record.get(3..)) else { continue };
        if path.is_empty() {
            continue;
        }
        let old_path = if status.contains(['R', 'C']) { records.next().filter(|old| !old.is_empty()) } else { None };
        entries.push(PathEntry { status, path, old_path });
    }
    entries
}

/// `git diff/show --name-status -z`: the status code is its own record, followed by the path or, for a rename/copy, by OLD then NEW (the
/// opposite order from `status -z`).
fn parse_name_status_z(output: &str) -> Vec<PathEntry<'_>> {
    let mut records = nul_records(output).into_iter();
    let mut entries = Vec::new();
    while let Some(status) = records.next() {
        if status.is_empty() {
            continue;
        }
        let old_path = if status.starts_with(['R', 'C']) { records.next().filter(|old| !old.is_empty()) } else { None };
        entries.push(PathEntry { status, path: records.next().unwrap_or_default(), old_path });
    }
    entries
}

struct NumstatEntry<'a> {
    additions: &'a str,
    deletions: &'a str,
    path: &'a str,
}

/// `git diff/show --numstat -z`: `<add>\t<del>\t<path>`, except a rename leaves the inline path EMPTY and appends two more records (old
/// path, then new path). Additions/deletions stay text so the caller can spot git's "-" for binary.
fn parse_numstat_z(output: &str) -> Vec<NumstatEntry<'_>> {
    let mut records = nul_records(output).into_iter();
    let mut entries = Vec::new();
    while let Some(record) = records.next() {
        let mut fields = record.splitn(3, '\t');
        let (Some(additions), Some(deletions), Some(mut path)) = (fields.next(), fields.next(), fields.next()) else { continue };
        if path.is_empty() {
            // The old path, then the new one.
            records.next();
            path = records.next().unwrap_or_default();
        }
        entries.push(NumstatEntry { additions, deletions, path });
    }
    entries
}

/// Parse `%(upstream:track)` ("[ahead 2, behind 1]", "[gone]", "") into `(ahead, behind)`.
fn parse_track(track: &str) -> (i64, i64) {
    let ahead = rt::re!(r"ahead (\d+)").exec(track);
    let behind = rt::re!(r"behind (\d+)").exec(track);
    (ahead.map_or(0, |found| count(found.str(1))), behind.map_or(0, |found| count(found.str(1))))
}

/// Split a stash's `%gs` subject ("WIP on main: 0a1afe4 pure rename", or "On main: my message") into the branch and the message tail.
fn parse_stash_subject(subject: &str) -> (&str, &str) {
    let Some((head, message)) = subject.split_once(": ") else { return ("", subject) };
    (head.strip_prefix("WIP on ").or_else(|| head.strip_prefix("On ")).unwrap_or(head), message)
}

/// mtime (ISO) of a file on this host; rejects when it does not exist.
async fn host_mtime(path: &str) -> Result<String> {
    rt::fs::stat(path).await.map(|stat| date::iso(stat.mtime.date()))
}

// boxes: the host side of `UntrackedFs` (a box route brings its own).
struct HostUntrackedFs;
#[async_trait(?Send)]
impl UntrackedFs for HostUntrackedFs {
    fn sep(&self) -> &'static str {
        "/"
    }
    fn join(&self, dir: &str, file: &str) -> String {
        path::join(&[dir, file])
    }
    async fn lstat(&self, path: &str) -> Result<UntrackedStat> {
        let stat = rt::fs::lstat(path).await?;
        Ok(UntrackedStat { is_symbolic_link: stat.is_symbolic_link(), is_file: stat.is_file() })
    }
    async fn readlink(&self, path: &str) -> Result<String> {
        rt::fs::readlink(path).await
    }
    async fn realpath(&self, path: &str) -> Result<String> {
        rt::fs::realpath(path).await
    }
    async fn read_head(&self, path: &str, length: usize) -> Result<Vec<u8>> {
        let handle = rt::fs::open(path, "r").await?;
        let head = handle.read_up_to(length, Some(0)).await;
        handle.close().await?;
        head
    }
}

/// Build the `diff --git` new-file patch git itself never emits for an untracked file. Best-effort: an unreadable path (deleted between
/// status and read, a directory, a permission error) yields an empty diff rather than a 500.
///
/// SECURITY: this is the one place the daemon reads a file by path with no git process in between, so it must not follow links out of
/// the repo. An untracked SYMLINK is rendered from its TARGET STRING (what `git diff` shows for a 120000-mode blob) and never opened;
/// otherwise `ln -s /etc/shadow x` would paste any daemon-readable host file into the patch. Nothing outside the project
/// (`cwd`) is read; a regular file is additionally realpath-checked, since a symlinked PARENT directory would escape too. `file` is
/// relative to `base`, itself relative to `cwd`.
async fn untracked_diff(cwd: &str, base: &str, file: &str, fs: &dyn UntrackedFs) -> GitDiffResponse {
    let placeholder = |reason: &str| GitDiffResponse {
        diff: format!("diff --git a/{file} b/{file}\nnew file mode 100644\nBinary files /dev/null and b/{file} differ\n{reason}\n"),
        binary: true,
    };

    let full = fs.join(&fs.join(cwd, base), file);
    if !full.starts_with(&fs.join(cwd, "/")) {
        return GitDiffResponse::default();
    }
    let Ok(info) = fs.lstat(&full).await else { return GitDiffResponse::default() };

    if info.is_symbolic_link {
        let Ok(target) = fs.readlink(&full).await else { return GitDiffResponse::default() };
        // git stores a symlink as a one-line blob holding the target, with no
        // trailing newline: mirror that exactly, including the "\ No newline" note.
        let header = format!("diff --git a/{file} b/{file}\nnew file mode 120000\nindex 0000000..0000000\n--- /dev/null\n+++ b/{file}\n");
        return GitDiffResponse { diff: format!("{header}@@ -0,0 +1 @@\n+{target}\n\\ No newline at end of file\n"), binary: false };
    }
    if !info.is_file {
        return GitDiffResponse::default();
    }
    let Ok((real_file, real_root)) = futures::try_join!(fs.realpath(&full), fs.realpath(cwd)) else { return GitDiffResponse::default() };
    if real_file != real_root && !real_file.starts_with(&format!("{real_root}{}", fs.sep())) {
        return GitDiffResponse::default();
    }

    let Ok(bytes) = fs.read_head(&full, UNTRACKED_DIFF_CAP + 1).await else { return GitDiffResponse::default() };
    if bytes.len() > UNTRACKED_DIFF_CAP {
        return placeholder("(untracked file larger than 1 MB)");
    }
    if bytes.contains(&0) {
        return placeholder("(untracked binary file)");
    }
    let content = buffer::into_utf8(bytes);

    // Drop the single trailing newline so the last line isn't rendered as an
    // extra empty addition; an empty file gets a zero-line hunk.
    let body = content.strip_suffix('\n').map_or(content.as_str(), |body| body.strip_suffix('\r').unwrap_or(body));
    let hunk = if body.is_empty() {
        String::new()
    } else {
        let lines: Vec<String> = body.split('\n').map(|line| format!("+{line}")).collect();
        format!("@@ -0,0 +1,{} @@\n{}\n", lines.len(), lines.join("\n"))
    };
    GitDiffResponse {
        diff: format!("diff --git a/{file} b/{file}\nnew file mode 100644\nindex 0000000..0000000\n--- /dev/null\n+++ b/{file}\n{hunk}"),
        binary: false,
    }
}

/// The one file's section of `diff` that git shows as a rename or a copy. A copy's original has its own section when it changed too.
fn paired_section(mut diff: &str) -> Option<&str> {
    loop {
        let (section, rest) = diff.split_at(diff.find("\ndiff --git ").map_or(diff.len(), |end| end + 1));
        if section.contains("\nrename to ") || section.contains("\ncopy to ") {
            return Some(section);
        }
        if rest.is_empty() {
            return None;
        }
        diff = rest;
    }
}

/// True when a diff is git's "binary" placeholder rather than text hunks. Both markers are matched as WHOLE LINES: an unanchored
/// substring check false-positives whenever the diffed file's own text contains the
/// phrase (e.g. this source file).
fn is_binary_diff(diff: &str) -> bool {
    rt::re!(r"^Binary files .* differ$", "m").test(diff) || rt::re!(r"^GIT binary patch$", "m").test(diff)
}

/// Join command stdout/stderr fragments into one trimmed blob (empty → `None`).
fn combine(parts: &[&str]) -> Option<String> {
    let joined = parts.iter().copied().filter(|part| !part.is_empty()).collect::<Vec<_>>().join("\n");
    let text = str16::trim(&joined);
    (!text.is_empty()).then(|| text.to_owned())
}

/// What a failed exec says: its stderr, cut at `max` characters, else the error's message.
pub fn err_text(error: &Error, max: usize) -> String {
    match error.prop("stderr").and_then(Value::as_str) {
        Some(stderr) if !stderr.is_empty() => stderr[..str16::byte_index(stderr, max)].to_owned(),
        _ => error.message().to_owned(),
    }
}

/// Per-connection filter for the `/events` stream: `project.git.changed` carries a whole status blob that is noise to everyone except
/// the clients watching that project, so it is delivered only to them and passes through untouched for every other event.
///
/// The decision is made on the event's real `type`. The substring test is only a cheap gate so no unrelated event pays for a JSON
/// parse: deciding on the substring ALONE silently dropped any event whose *payload* happened to quote that literal (a terminal
/// echoing it, a to-do naming it), and dropped it on every unscoped stream, i.e. all of them.
pub fn passes_git_event_filter(data: &str, watched_project: Option<&str>) -> bool {
    if !data.contains("\"project.git.changed\"") {
        return true;
    }
    // Not parseable: not ours to filter.
    let Ok(event) = json::parse(data) else { return true };
    if event.get("type").and_then(Value::as_str) != Some("project.git.changed") {
        return true;
    }
    let path = event.get("payload").and_then(|payload| payload.get("path")).and_then(Value::as_str);
    watched_project.is_some() && path == watched_project
}

/// How often a WATCHED project's status is re-read.
const WATCH_INTERVAL_MS: i64 = 2000;

/// How many modification times a content stamp reads at once.
const STAMP_CONCURRENCY: usize = 100;

/// How many of a box's changed files a content stamp covers: each modification time is a call to the box.
const BOX_STAMPED_FILES_MAX: usize = 100;

/// Change-detection key for a status snapshot. `last_fetched` is deliberately excluded: it is the mtime of .git/FETCH_HEAD, which the
/// Git tab's own background auto-fetch bumps every 60s; keeping it in the key made an otherwise idle repo push a no-op "change" on that
/// cadence to every subscriber.
fn watch_key(status: &GitStatusResponse) -> String {
    json::stringify(&GitStatusResponse { last_fetched: None, ..status.clone() })
}

/// One watched project. Its identity (`Rc::ptr_eq`) tells a poll that its loop was replaced.
#[derive(Default)]
struct Watched {
    subscribers: Cell<i64>,
    timer: RefCell<Option<Timer>>,
    previous: RefCell<Option<String>>,
    stopped: Cell<bool>,
}

impl Watched {
    fn stop(&self) {
        self.stopped.set(true);
        if let Some(timer) = self.timer.take() {
            timer.clear();
        }
    }
}

/// `onChange(path, status)`.
pub type GitStatusChanged = Rc<dyn Fn(&str, &GitStatusResponse)>;

/// `Pick<GitService, "status" | "contentStamp">`: what a [`GitWatcher`] polls.
#[async_trait(?Send)]
pub trait WatchedGit: GitStatusReader {
    /// Text that changes when one of `files` (as `status` lists them) is written again, which its status alone does not tell: the
    /// modification times, in a box of the first `BOX_STAMPED_FILES_MAX`.
    async fn content_stamp(&self, cwd: &str, files: &[GitFileChange]) -> Result<String>;
}
#[async_trait(?Send)]
impl WatchedGit for GitService {
    async fn content_stamp(&self, cwd: &str, files: &[GitFileChange]) -> Result<String> {
        if files.is_empty() {
            return Ok(String::new());
        }
        let known = self.paths_to_top.borrow().get(cwd).cloned();
        let to_top = match known {
            Some(to_top) => to_top,
            None => {
                let to_top = self.path_to_top(cwd).await?;
                self.paths_to_top.borrow_mut().insert(cwd.to_owned(), to_top.clone());
                to_top
            }
        };
        let base = path::join(&[cwd, &to_top]);
        let route = self.route_for(cwd).await?;
        let stamped = if route.is_some() { &files[..files.len().min(BOX_STAMPED_FILES_MAX)] } else { files };
        let (base, route) = (&base, route.as_ref());
        let times = stamped.iter().map(|file| async move {
            let time = match route {
                Some(route) => (route.mtime)(route.fs.join(base, &file.path)).await,
                None => host_mtime(&path::join(&[base, &file.path])).await,
            };
            // A deleted file has no time, and its status says so.
            time.unwrap_or_default()
        });
        let times: Vec<String> = futures::stream::iter(times).buffered(STAMP_CONCURRENCY).collect().await;
        // None found: the top directory may be another one (`git init` in the project). Asked again next time.
        if times.iter().all(String::is_empty) {
            self.paths_to_top.borrow_mut().shift_remove(cwd);
        }
        Ok(times.join(","))
    }
}

/// Refcounted per-project status poller behind the `project.git.changed` event. Shared as `Rc<GitWatcher>`.
///
/// Two properties make this cheap enough to run in the daemon: it polls ONLY projects at least one `/events?project=…` client is
/// currently looking at (subscribe/unsubscribe are refcounted, so several clients on one project cost one poll loop), and it emits
/// only when the SERIALIZED status or a changed file's modification time actually differs, so an idle repo is silent. Polling
/// rather than `fs.watch` is deliberate: recursive watches are unportable and a busy repo (a build writing into the tree) would
/// fire thousands of times per second.
///
/// Each loop is a self-rescheduling timeout, never an interval: a status read that takes longer than the period must not stack up
/// behind itself. The timer is `unref`ed so a watcher can never hold the process open at shutdown.
pub struct GitWatcher {
    watched: RefCell<IndexMap<String, Rc<Watched>>>,
    git: Rc<dyn WatchedGit>,
    on_change: GitStatusChanged,
}

impl GitWatcher {
    /// `git`: a [`GitService`], or a test's fake.
    pub fn new(git: Rc<dyn WatchedGit>, on_change: GitStatusChanged) -> Rc<Self> {
        Rc::new(Self { watched: RefCell::default(), git, on_change })
    }

    async fn poll(self: Rc<Self>, path: String) {
        let Some(entry) = self.watched.borrow().get(&path).cloned() else { return };
        if entry.stopped.get() {
            return;
        }
        let read = async {
            let status = self.git.status(&path).await?;
            let serialized = watch_key(&status) + &self.git.content_stamp(&path, &status.files).await?;
            Ok::<_, Error>((status, serialized))
        };
        match read.await {
            Ok((status, serialized)) => {
                // The first read only seeds the baseline: a subscriber has just fetched
                // the status itself, so announcing it again would be pure noise.
                let changed = entry.previous.borrow().as_ref().is_some_and(|previous| *previous != serialized);
                if changed {
                    (self.on_change)(&path, &status);
                }
                *entry.previous.borrow_mut() = Some(serialized);
            }
            // Git unavailable: the baseline stays, so recovery emits what changed
            // meanwhile. Without one, "" equals no status and recovery emits.
            Err(_) => {
                entry.previous.borrow_mut().get_or_insert_default();
            }
        }
        let current = self.watched.borrow().get(&path).is_some_and(|other| Rc::ptr_eq(other, &entry));
        if entry.stopped.get() || !current {
            return;
        }
        let again = move || rt::spawn(self.poll(path)).detach();
        *entry.timer.borrow_mut() = Some(set_timeout(WATCH_INTERVAL_MS, again).unref());
    }

    /// Register interest in `path`, starting the poll loop on the first subscriber.
    pub fn subscribe(self: &Rc<Self>, path: &str) {
        let known = self.watched.borrow().get(path).cloned();
        if let Some(entry) = known {
            entry.subscribers.set(entry.subscribers.get() + 1);
            return;
        }
        let created = Rc::new(Watched { subscribers: Cell::new(1), ..Watched::default() });
        self.watched.borrow_mut().insert(path.to_owned(), created);
        rt::spawn(self.clone().poll(path.to_owned())).detach();
    }

    /// Drop one subscriber; the last one out stops and forgets the loop.
    pub fn unsubscribe(&self, path: &str) {
        let known = self.watched.borrow().get(path).cloned();
        let Some(entry) = known else { return };
        entry.subscribers.set(entry.subscribers.get() - 1);
        if entry.subscribers.get() > 0 {
            return;
        }
        entry.stop();
        self.watched.borrow_mut().shift_remove(path);
    }

    /// Stop every loop (daemon shutdown).
    pub fn stop(&self) {
        let entries = self.watched.take();
        for entry in entries.values() {
            entry.stop();
        }
    }
}

#[cfg(test)]
#[path = "git_test.rs"]
pub(crate) mod git_test;

#[cfg(test)]
#[path = "git_remote_url_test.rs"]
mod git_remote_url_test;
