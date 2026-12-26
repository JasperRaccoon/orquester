//! Port of apps/daemon/src/agent-host/checkpoints/git.ts
//!
//! Checkpoints: the bounded `git` process runner (spec §5.4).
//!
//! Every git process runs under a shared permit pool (8 by default) with a 30 s timeout and a 1 MB default output cap; capture commands
//! additionally retry twice, 75 ms apart, on a transient `.lock`/`ENOENT` exit, because a concurrent user-run git command holds the
//! same locks.
//!
//! The env is **explicit**, never a copy of the process's own (§3.1): the host hands one `git_env` to the factory and every child sees
//! exactly that, plus the per-call overrides (`GIT_INDEX_FILE` and the fixed identity) a capture needs.
//!
//! Ported from T3 Code (MIT): apps/server/src/vcs/VcsProcess.ts
use async_trait::async_trait;
use indexmap::IndexMap;
use orq_agent_host_session_tools_1::agent_host::support::spawn::ProviderChild;
use rt::abort::AbortSignal;
use rt::{Env, Error, ErrorClass, Result, str16};
use serde_json::{Map, Value};
use std::borrow::Cow;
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
    /// Capture-only: retry a transient lock/ENOENT failure (§5.4). Ignored with `on_stdout_chunk`: a retry replays the command from the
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
}
impl ErrorClass for GitSpawnError {
    fn name(&self) -> Cow<'static, str> {
        "GitSpawnError".into()
    }
    fn message(&self) -> String {
        format!("git failed to start ({}): {}", self.operation, self.cause)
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

/// Classify before discarding stderr; keep paths and process output out of errors.
fn is_transient_git_exit(stderr: &str) -> bool {
    rt::re!(r#"unable to create [^\n]*\.lock['"]?: file exists"#, "i").test(stderr)
        || rt::re!(r"(?:unable to stat|lstat\(|error: open\()[^\n]+: no such file or directory", "i").test(stderr)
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
    /// The complete environment for every git child (§3.1).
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

/// A runner with its own permit pool, which is host-wide in production because the host builds one checkpoint service.
///
/// It adds two variables unless `git_env` already names them: `GIT_TERMINAL_PROMPT=0`, so a misconfigured repo can never park a child on
/// a credential prompt the host cannot answer; and `LC_ALL=C`, so the transient-failure classification reads git's own English messages
/// whatever the host locale is. Paths are unaffected: every command that names one uses `-z`.
pub fn create_git_runner(options: GitRunnerOptions) -> Rc<dyn GitRunner> {
    todo!()
}
