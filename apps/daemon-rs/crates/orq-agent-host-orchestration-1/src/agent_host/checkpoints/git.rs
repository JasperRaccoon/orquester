//! Port of apps/daemon/src/agent-host/checkpoints/git.ts
//!
//! Checkpoints: the bounded `git` process runner.
//!
//! Every git process runs under a shared permit pool (8 by default) with a 30 s timeout and a 1 MB default output cap; capture commands
//! additionally retry twice, 75 ms apart, on a transient `.lock`/`ENOENT` exit, because a concurrent user-run git command holds the
//! same locks.
//!
//! The env is **explicit**, never a copy of the process's own: the host hands one `git_env` to the factory and every child sees
//! exactly that, plus the per-call overrides (`GIT_INDEX_FILE` and the fixed identity) a capture needs.
//!
//! Ported from T3 Code (MIT): apps/server/src/vcs/VcsProcess.ts
use async_trait::async_trait;
use indexmap::IndexMap;
use orq_agent_host_session_tools_1::agent_host::support::spawn::{ChildExitReason, ProviderChild, SpawnProviderChildOptions, spawn_provider_child};
use rt::abort::AbortSignal;
use rt::fs::{constants::X_OK, sync as fs};
use rt::time::{set_timeout, sleep};
use rt::{Deferred, Env, Error, ErrorClass, Result, path, str16};
use serde_json::{Map, Value};
use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::Rc;

const GIT_DEFAULT_TIMEOUT_MS: i64 = 30_000;
const GIT_DEFAULT_MAX_OUTPUT_BYTES: usize = 1_000_000;
const GIT_DEFAULT_CONCURRENCY: usize = 8;
const GIT_TRANSIENT_RETRIES: i64 = 2;
const GIT_TRANSIENT_RETRY_DELAY_MS: i64 = 75;
const OUTPUT_TRUNCATED_MARKER: &str = "\n\n[truncated]";

rt::string_enum! {
    /// [`GitRunInput::output_mode`]: `truncate` keeps what fits; `error` fails rather than return a half answer.
    pub enum GitOutputMode { Truncate = "truncate", Error = "error" }
}

/// One git command.
#[derive(Clone, Default)]
pub struct GitRunInput {
    /// Names the step in an error message. Never a path, never user text.
    pub operation: String,
    pub cwd: String,
    pub args: Vec<String>,
    /// Merged over the base git env; a key set to `None` is removed.
    pub env: IndexMap<String, Option<String>>,
    pub stdin: Option<String>,
    pub allow_non_zero_exit: bool,
    /// Default 30 s.
    pub timeout_ms: Option<i64>,
    /// Default 1 MB.
    pub max_output_bytes: Option<usize>,
    /// Default `truncate`.
    pub output_mode: Option<GitOutputMode>,
    pub append_truncation_marker: bool,
    /// Called with every stdout chunk **before** the output cap is applied, so a caller can scan an arbitrarily long stream while
    /// retaining almost none of it (the `ls-files -v` flag scan does exactly that).
    pub on_stdout_chunk: Option<Rc<dyn Fn(&[u8])>>,
    /// Capture-only: retry a transient lock/ENOENT failure. Ignored with `on_stdout_chunk`: a retry replays the command from the
    /// start, and would feed a stateful scanner twice.
    pub retry_transient: bool,
    /// Aborts the wait early: the recovery budget's outer deadline.
    pub signal: Option<AbortSignal>,
}

/// What a git command answered.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GitRunResult {
    /// 128 for a child ended by a signal.
    pub exit_code: i64,
    pub stdout: String,
    pub stderr: String,
    pub stdout_truncated: bool,
}

/// The base class of every git failure, and what a caller throws for an answer git cannot give. The others are their own types, so
/// `error instanceof GitError` is [`GitError::is`], not a downcast.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GitError {
    pub operation: String,
    pub message: String,
}
impl GitError {
    /// `new GitError(operation, message)`.
    pub fn new(operation: impl Into<String>, message: impl Into<String>) -> Self {
        Self { operation: operation.into(), message: message.into() }
    }
    /// `error instanceof GitError`: the base class or any git failure below.
    pub fn is(error: &Error) -> bool {
        error.is::<GitError>()
            || error.is::<GitSpawnError>()
            || error.is::<GitTimeoutError>()
            || error.is::<GitAbortedError>()
            || error.is::<GitOutputLimitError>()
            || error.is::<GitExitError>()
    }
}
impl ErrorClass for GitError {
    fn name(&self) -> Cow<'static, str> {
        "GitError".into()
    }
    fn message(&self) -> String {
        self.message.clone()
    }
    fn props(&self) -> Map<String, Value> {
        props([("operation", self.operation.clone().into())])
    }
}

fn props<const N: usize>(entries: [(&str, Value); N]) -> Map<String, Value> {
    entries.into_iter().map(|(key, value)| (key.to_owned(), value)).collect()
}

/// git could not be started. Private in TS too: callers see its message.
struct GitSpawnError {
    operation: String,
    /// The spawn failure's message.
    cause: String,
    /// The spawn failure's own code: `ENOENT`, or what a box's link failed with.
    code: Option<String>,
}
impl ErrorClass for GitSpawnError {
    fn name(&self) -> Cow<'static, str> {
        "GitSpawnError".into()
    }
    fn message(&self) -> String {
        format!("git failed to start ({}): {}", self.operation, self.cause)
    }
    fn code(&self) -> Option<String> {
        self.code.clone()
    }
    fn props(&self) -> Map<String, Value> {
        props([("operation", self.operation.clone().into())])
    }
}

/// The command outran its own timeout.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GitTimeoutError {
    pub operation: String,
    pub timeout_ms: i64,
}
impl GitTimeoutError {
    /// `new GitTimeoutError(operation, timeoutMs)`.
    pub fn new(operation: impl Into<String>, timeout_ms: i64) -> Self {
        Self { operation: operation.into(), timeout_ms }
    }
}
impl ErrorClass for GitTimeoutError {
    fn name(&self) -> Cow<'static, str> {
        "GitTimeoutError".into()
    }
    fn message(&self) -> String {
        format!("git timed out after {}ms ({})", self.timeout_ms, self.operation)
    }
    fn props(&self) -> Map<String, Value> {
        props([("operation", self.operation.clone().into()), ("timeoutMs", self.timeout_ms.into())])
    }
}

/// The caller's budget expired before (or while) this command ran.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GitAbortedError {
    pub operation: String,
}
impl GitAbortedError {
    /// `new GitAbortedError(operation)`.
    pub fn new(operation: impl Into<String>) -> Self {
        Self { operation: operation.into() }
    }
}
impl ErrorClass for GitAbortedError {
    fn name(&self) -> Cow<'static, str> {
        "GitAbortedError".into()
    }
    fn message(&self) -> String {
        format!("git was aborted before it could finish ({})", self.operation)
    }
    fn props(&self) -> Map<String, Value> {
        props([("operation", self.operation.clone().into())])
    }
}

/// More output than the cap, with [`GitOutputMode::Error`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GitOutputLimitError {
    pub operation: String,
    pub max_bytes: usize,
}
impl GitOutputLimitError {
    /// `new GitOutputLimitError(operation, maxBytes)`.
    pub fn new(operation: impl Into<String>, max_bytes: usize) -> Self {
        Self { operation: operation.into(), max_bytes }
    }
}
impl ErrorClass for GitOutputLimitError {
    fn name(&self) -> Cow<'static, str> {
        "GitOutputLimitError".into()
    }
    fn message(&self) -> String {
        format!("git produced more than {} bytes ({})", self.max_bytes, self.operation)
    }
    fn props(&self) -> Map<String, Value> {
        props([("operation", self.operation.clone().into()), ("maxBytes", self.max_bytes.into())])
    }
}

/// A non-zero exit the caller did not allow.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GitExitError {
    pub operation: String,
    pub exit_code: i64,
    pub stderr: String,
    /// A concurrent user-run git command held the same lock; worth retrying.
    pub retryable: bool,
}
impl GitExitError {
    /// `new GitExitError(operation, exitCode, stderr)`; `retryable` is read off `stderr`.
    pub fn new(operation: impl Into<String>, exit_code: i64, stderr: impl Into<String>) -> Self {
        let stderr = stderr.into();
        Self { operation: operation.into(), exit_code, retryable: is_transient_git_exit(&stderr), stderr }
    }
}
impl ErrorClass for GitExitError {
    fn name(&self) -> Cow<'static, str> {
        "GitExitError".into()
    }
    fn message(&self) -> String {
        let detail = first_line(&self.stderr);
        let detail = if detail.is_empty() { detail } else { format!(": {detail}") };
        format!("git exited with {} ({}){detail}", self.exit_code, self.operation)
    }
    fn props(&self) -> Map<String, Value> {
        props([
            ("operation", self.operation.clone().into()),
            ("exitCode", self.exit_code.into()),
            ("stderr", self.stderr.clone().into()),
            ("retryable", self.retryable.into()),
        ])
    }
}

fn first_line(text: &str) -> String {
    let line = str16::trim(text).split('\n').next().unwrap_or_default();
    if str16::len(line) > 200 { format!("{}…", str16::slice(line, 0, 200)) } else { line.to_owned() }
}

fn is_transient_git_exit(stderr: &str) -> bool {
    rt::re!(r#"unable to create [^\n]*\.lock['"]?: file exists"#, "i").test(stderr)
        || rt::re!(r"(?:unable to stat|lstat\(|error: open\()[^\n]+: no such file or directory", "i").test(stderr)
}

/// A counting semaphore. The permit pool is per service instance, which is host-wide in production because the host builds one checkpoint
/// service.
struct Semaphore {
    available: Cell<usize>,
    waiters: RefCell<VecDeque<Deferred<()>>>,
}
impl Semaphore {
    fn new(permits: usize) -> Rc<Self> {
        Rc::new(Self { available: Cell::new(permits.max(1)), waiters: RefCell::default() })
    }
    async fn acquire(self: &Rc<Self>) -> Permit {
        if self.available.get() > 0 {
            self.available.set(self.available.get() - 1);
        } else {
            let turn = Deferred::new();
            self.waiters.borrow_mut().push_back(turn.clone());
            turn.promise().await;
        }
        Permit(self.clone())
    }
}
/// Dropping it releases: the next waiter takes it over.
struct Permit(Rc<Semaphore>);
impl Drop for Permit {
    fn drop(&mut self) {
        let next = self.0.waiters.borrow_mut().pop_front();
        match next {
            Some(next) => {
                next.resolve(());
            }
            None => self.0.available.set(self.0.available.get() + 1),
        }
    }
}

/// What a [`GitSpawn`] starts.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GitSpawnInput {
    pub args: Vec<String>,
    pub env: Env,
    /// Variables to remove from the environment the child would otherwise inherit.
    pub unset: Vec<String>,
    pub cwd: String,
}

/// boxes: how one git child is started. Absent: `spawn_provider_child` on this machine with the binary resolved against `git_env`'s
/// PATH. A box runner (`checkpoints/box_git.rs`) starts it in the box instead; `unset` names variables to remove from the box's own
/// environment.
pub type GitSpawn = Rc<dyn Fn(GitSpawnInput) -> Result<Rc<ProviderChild>>>;

/// boxes: the few file operations a capture makes beside git, for a repository in a box.
#[async_trait(?Send)]
pub trait GitRunnerFiles {
    /// A missing file is fine.
    async fn rm(&self, path: &str) -> Result<()>;
    async fn exists(&self, path: &str) -> Result<bool>;
}

/// What [`create_git_runner`] is built with.
#[derive(Clone, Default)]
pub struct GitRunnerOptions {
    /// The complete environment for every git child.
    pub git_env: Env,
    /// boxes: start each git child elsewhere (see [`GitSpawn`]).
    pub spawn: Option<GitSpawn>,
    /// boxes: with `spawn`, the repository's files are not on this machine.
    pub files: Option<Rc<dyn GitRunnerFiles>>,
}

/// Runs git commands, bounded.
#[async_trait(?Send)]
pub trait GitRunner {
    /// Fails with one of this module's errors ([`GitError::is`]).
    async fn run(&self, input: GitRunInput) -> Result<GitRunResult>;
    /// boxes: the file operations for the repository at `cwd` when it is NOT on this machine (`None`: use the file system here). A
    /// capture then skips the live-index reuse, which needs timestamp writes the box protocol does not carry, and builds a fresh index:
    /// slower, same checkpoint.
    async fn files_for(&self, cwd: &str) -> Result<Option<Rc<dyn GitRunnerFiles>>> {
        Ok(None)
    }
}

struct BoundedGitRunner {
    env: Env,
    permits: Rc<Semaphore>,
    binary: RefCell<Option<String>>,
    spawn: Option<GitSpawn>,
    files: Option<Rc<dyn GitRunnerFiles>>,
}
impl BoundedGitRunner {
    async fn run_once(&self, input: &GitRunInput) -> Result<GitRunResult> {
        // An abort that arrived while this call was queued must not spend a process: the permit wait is unbounded by design (8 permits,
        // 30 s each), so a recovery budget that expired in the queue would otherwise still spawn and run to its own timeout.
        throw_if_aborted(input)?;
        let _permit = self.permits.acquire().await;
        throw_if_aborted(input)?;
        if let Some(spawn) = &self.spawn {
            return run_git(input, &self.env, |start| spawn(start)).await;
        }
        let binary = self.binary.borrow_mut().get_or_insert_with(|| resolve_git_binary(&self.env)).clone();
        run_git(input, &self.env, |start| {
            spawn_provider_child(SpawnProviderChildOptions { command: binary, args: start.args, env: start.env, cwd: start.cwd, kill_grace_ms: None })
        })
        .await
    }

    async fn run(&self, input: GitRunInput) -> Result<GitRunResult> {
        // A retry replays the command from the start, so it can never be combined with a streaming scanner: attempt 2 would re-feed a
        // stateful consumer mid-record.
        if !input.retry_transient || input.on_stdout_chunk.is_some() {
            return self.run_once(&input).await;
        }
        let mut attempt = 0;
        loop {
            let error = match self.run_once(&input).await {
                Ok(result) => return Ok(result),
                Err(error) => error,
            };
            let retryable = error.downcast_ref::<GitExitError>().is_some_and(|error| error.retryable);
            if !retryable || attempt >= GIT_TRANSIENT_RETRIES || input.signal.as_ref().is_some_and(AbortSignal::aborted) {
                return Err(error);
            }
            attempt += 1;
            sleep(GIT_TRANSIENT_RETRY_DELAY_MS).await;
        }
    }
}

struct SharedGitRunner(Rc<BoundedGitRunner>);
#[async_trait(?Send)]
impl GitRunner for SharedGitRunner {
    /// Runs to its end even if the caller drops it, so a child is always waited for and its permit given back.
    async fn run(&self, input: GitRunInput) -> Result<GitRunResult> {
        let runner = self.0.clone();
        rt::spawn(async move { runner.run(input).await }).await
    }
    async fn files_for(&self, _cwd: &str) -> Result<Option<Rc<dyn GitRunnerFiles>>> {
        Ok(self.0.files.clone())
    }
}

/// An already-aborted signal never fires `abort` again, so it is checked, not listened for.
fn throw_if_aborted(input: &GitRunInput) -> Result<()> {
    if input.signal.as_ref().is_some_and(AbortSignal::aborted) {
        return Err(GitAbortedError::new(&input.operation).into());
    }
    Ok(())
}

async fn run_git(input: &GitRunInput, base_env: &Env, spawn: impl FnOnce(GitSpawnInput) -> Result<Rc<ProviderChild>>) -> Result<GitRunResult> {
    let timeout_ms = input.timeout_ms.unwrap_or(GIT_DEFAULT_TIMEOUT_MS);
    let max_output_bytes = input.max_output_bytes.unwrap_or(GIT_DEFAULT_MAX_OUTPUT_BYTES);
    let whole = input.output_mode == Some(GitOutputMode::Error);

    let mut start = GitSpawnInput { args: input.args.clone(), env: base_env.clone(), unset: Vec::new(), cwd: input.cwd.clone() };
    for (key, value) in &input.env {
        match value {
            None => {
                start.env.shift_remove(key);
                start.unset.push(key.clone());
            }
            Some(value) => {
                start.env.insert(key.clone(), value.clone());
            }
        }
    }
    let failed = |error: &Error| {
        let code = error.code().map(|code| code.to_string());
        Error::from(GitSpawnError { operation: input.operation.clone(), cause: error.message().to_owned(), code })
    };
    let child = spawn(start).map_err(|error| failed(&error))?;

    let stdout = Rc::new(CappedBuffer::new(max_output_bytes));
    let stderr = Rc::new(CappedBuffer::new(64 * 1024));
    let limit_exceeded = Rc::new(Cell::new(false));
    let (kept, exceeded, scan, ending) = (stdout.clone(), limit_exceeded.clone(), input.on_stdout_chunk.clone(), Rc::downgrade(&child));
    child.stdout.on_data(move |chunk| {
        if let Some(scan) = &scan {
            scan(chunk);
        }
        if !kept.push(chunk) {
            exceeded.set(true);
            if whole && let Some(child) = ending.upgrade() {
                child.kill().detach();
            }
        }
    });
    let kept = stderr.clone();
    child.stderr.on_data(move |chunk| {
        kept.push(chunk);
    });
    let closed = [&child.stdout, &child.stderr].map(|stream| {
        let closed = Deferred::new();
        let close = closed.clone();
        stream.once_close(move || {
            close.resolve(());
        });
        stream.on_error(|_| ());
        closed.promise()
    });
    // EPIPE: git closed stdin because it had read all it wanted. Not an error for us: the exit code is what decides the outcome.
    child.stdin.on_error(|_| ());
    match &input.stdin {
        Some(text) => child.stdin.end_with(text),
        None => child.stdin.end(),
    }

    let aborted = Rc::new(Cell::new(false));
    let abort = input.signal.as_ref().map(|signal| {
        let (aborted, child) = (aborted.clone(), child.clone());
        let listener = signal.on_abort(move |_| {
            aborted.set(true);
            child.kill().detach();
        });
        (signal, listener)
    });
    let timed_out = Rc::new(Cell::new(false));
    let (late, expired) = (child.clone(), timed_out.clone());
    let timer = set_timeout(timeout_ms, move || {
        expired.set(true);
        late.kill().detach();
    });

    let reason = child.exited.clone().await;
    for closed in closed {
        closed.await;
    }
    timer.clear();
    if let Some((signal, listener)) = abort {
        signal.off(listener);
    }
    // A killed child can still exit 0-ish under `allow_non_zero_exit`; the expiry or the abort is the outcome that matters, never the
    // corpse's exit code.
    if timed_out.get() {
        return Err(GitTimeoutError::new(&input.operation, timeout_ms).into());
    }
    if aborted.get() {
        return Err(GitAbortedError::new(&input.operation).into());
    }
    let exit_code = match &reason {
        ChildExitReason::SpawnError { error } => return Err(failed(error)),
        ChildExitReason::Exit { code } => *code,
        ChildExitReason::Signal { .. } => 128,
    };
    if limit_exceeded.get() && whole {
        return Err(GitOutputLimitError::new(&input.operation, max_output_bytes).into());
    }
    // A git ended by a signal, or by its box's link, gave no answer, whatever the caller allows.
    if matches!(reason, ChildExitReason::Signal { .. }) {
        return Err(GitExitError::new(&input.operation, exit_code, stderr.text("")).into());
    }
    let result = GitRunResult {
        exit_code,
        stdout: stdout.text(if input.append_truncation_marker { OUTPUT_TRUNCATED_MARKER } else { "" }),
        stderr: stderr.text(""),
        stdout_truncated: stdout.truncated.get(),
    };
    if !input.allow_non_zero_exit && exit_code != 0 {
        return Err(GitExitError::new(&input.operation, exit_code, result.stderr).into());
    }
    Ok(result)
}

/// Retains at most `max` bytes and notes that it dropped some.
struct CappedBuffer {
    kept: RefCell<Vec<u8>>,
    max: usize,
    truncated: Cell<bool>,
}
impl CappedBuffer {
    fn new(max: usize) -> Self {
        Self { kept: RefCell::default(), max, truncated: Cell::new(false) }
    }
    /// False once the cap has been exceeded.
    fn push(&self, chunk: &[u8]) -> bool {
        let mut kept = self.kept.borrow_mut();
        let room = self.max - kept.len();
        // A full buffer refuses even an empty chunk.
        let fits = room > 0 && chunk.len() <= room;
        kept.extend_from_slice(&chunk[..chunk.len().min(room)]);
        if !fits {
            self.truncated.set(true);
        }
        fits
    }
    fn text(&self, marker: &str) -> String {
        let text = String::from_utf8_lossy(&self.kept.borrow()).into_owned();
        if self.truncated.get() { text + marker } else { text }
    }
}

/// Resolve `git` against the env's own PATH. A bare name would be resolved against the *daemon's* PATH by the OS, which is not the PATH
/// the host was configured with.
fn resolve_git_binary(env: &Env) -> String {
    let name = if cfg!(windows) { "git.exe" } else { "git" };
    let dirs = env.get("PATH").or_else(|| env.get("Path")).map_or("", String::as_str);
    let mut candidates = dirs.split(if cfg!(windows) { ';' } else { ':' }).filter(|dir| !dir.is_empty()).map(|dir| path::join(&[dir, name]));
    // Last resort: let the OS resolve it and fail loudly if it cannot.
    candidates.find(|candidate| fs::access(candidate, X_OK).is_ok()).unwrap_or_else(|| name.to_owned())
}

/// A runner with its own permit pool, which is host-wide in production because the host builds one checkpoint service.
///
/// It adds two variables unless `git_env` already names them: `GIT_TERMINAL_PROMPT=0`, so a misconfigured repo can never park a child on
/// a credential prompt the host cannot answer; and `LC_ALL=C`, so the transient-failure classification reads git's own English messages
/// whatever the host locale is. Paths are unaffected: every command that names one uses `-z`.
pub fn create_git_runner(options: GitRunnerOptions) -> Rc<dyn GitRunner> {
    let mut env = Env::from([("GIT_TERMINAL_PROMPT".to_owned(), "0".to_owned()), ("LC_ALL".to_owned(), "C".to_owned())]);
    env.extend(options.git_env);
    let runner = BoundedGitRunner {
        env,
        permits: Semaphore::new(GIT_DEFAULT_CONCURRENCY),
        binary: RefCell::default(),
        spawn: options.spawn,
        files: options.files,
    };
    Rc::new(SharedGitRunner(Rc::new(runner)))
}

#[cfg(test)]
#[path = "git_test.rs"]
mod git_test;
