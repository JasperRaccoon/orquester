//! Port of apps/daemon/src/devices/android/exec.ts: run one host program without a shell (the device toolchain and the local
//! Android host). Output collected (capped), an optional line callback for progress, a timeout and an abort signal that end it
//! SIGTERM → SIGKILL. [`ExecFn`] is the seam tests replace with a fake.
use rt::abort::AbortSignal;
use rt::{Env, LocalBoxFuture};
use std::rc::Rc;

#[derive(Clone, Default)]
pub struct ExecOptions {
    /// The daemon's environment when `None`.
    pub env: Option<Env>,
    pub cwd: Option<String>,
    pub signal: Option<AbortSignal>,
    pub timeout_ms: Option<i64>,
    /// Written to stdin, which is then closed (`yes | sdkmanager --licenses`).
    pub input: Option<String>,
    /// Every output line (stdout and stderr; `\r`-separated progress counts as lines).
    pub on_line: Option<Rc<dyn Fn(&str)>>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ExecResult {
    /// The exit code; 128 + the signal number when a signal ended it; -1 when it did not start.
    pub exit_code: i64,
    pub stdout: String,
    pub stderr: String,
    /// The timeout ended it (absent in TS otherwise).
    pub timed_out: bool,
}

/// `(command, args, options)`: run a program to completion. Call it as `exec(command.into(), args, ExecOptions { .. }).await`.
pub type ExecFn = Rc<dyn Fn(String, Vec<String>, ExecOptions) -> LocalBoxFuture<'static, rt::Result<ExecResult>>>;

/// Kept output per stream, in UTF-16 units; the tail wins.
const OUTPUT_CAP: usize = 1024 * 1024;
const KILL_GRACE_MS: i64 = 5_000;

/// Split a growing buffer into complete lines (`\n` or `\r`; trimmed, empty ones skipped); returns the unfinished rest.
pub fn split_lines(buffer: &str, on_line: &dyn Fn(&str)) -> String {
    todo!()
}

/// `execFile`: the real [`ExecFn`]. The program runs to its end even if the future is dropped.
pub async fn exec_file(command: &str, args: &[String], options: ExecOptions) -> rt::Result<ExecResult> {
    todo!()
}

/// [`exec_file`] as an [`ExecFn`].
pub fn exec_file_fn() -> ExecFn {
    Rc::new(|command, args, options| Box::pin(async move { exec_file(&command, &args, options).await }))
}

/// The last non-empty line of a result's output, for an error message (no secrets are printed by these tools); "" when it has
/// none.
pub fn last_line(result: &ExecResult) -> String {
    todo!()
}
