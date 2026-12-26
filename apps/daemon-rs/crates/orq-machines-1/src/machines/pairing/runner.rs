//! Port of apps/daemon/src/machines/pairing/runner.ts
//!
//! The process seam of pairing over SSH: every `ssh` run goes through a [`SshProcessRunner`], so tests drive the whole flow with a fake. The real one
//! spawns the binary directly (never a shell), feeds `input` on stdin and keeps bounded output.
use rt::{LocalBoxFuture, Result};
use std::rc::Rc;

/// How an `ssh` run ended. Raw output is never logged or returned to a client.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SshRunResult {
    /// Exit code; `None` when killed (timeout) or it could not start.
    pub code: Option<i64>,
    pub stdout: String,
    pub stderr: String,
    /// The run hit its deadline and was killed.
    pub timed_out: bool,
    /// It could not start (`ENOENT`: no `ssh` on the daemon's PATH).
    pub spawn_error: Option<String>,
}

/// Options of one run.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct SshRunOptions {
    /// Written to stdin, then stdin is closed (scripts and secrets travel only this way).
    pub input: Option<String>,
    pub timeout_ms: i64,
}

/// `(file, args, options)`. [`spawn_ssh_runner`]'s never fails; an injected one may.
pub type SshProcessRunner = Rc<dyn Fn(String, Vec<String>, SshRunOptions) -> LocalBoxFuture<'static, Result<SshRunResult>>>;

/// Output kept per stream, in UTF-16 units: the end is what matters for errors, and probes are a few lines.
const MAX_OUTPUT_CHARS: usize = 256 * 1024;

/// TS `spawnSshRunner`: the real runner. It runs with `LC_ALL=C`: classification reads OpenSSH's English messages.
pub fn spawn_ssh_runner() -> SshProcessRunner {
    todo!()
}
