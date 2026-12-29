//! Port of apps/daemon/src/plugins/install-step.ts
//!
//! What the plugin installers (ts-rust, the Knowledge Graph runtime) share: a bounded install step and tar.
use rt::abort::AbortSignal;
use rt::process::{ExecException, ExecFileOptions, exec_file};
use rt::{Env, Error, ErrorClass, Result, num, re, str16};

/// The name of one installer's step.
pub trait InstallStep {
    /// The installer's error, which names the step that failed.
    type Failure: ErrorClass;
    fn failure(self, message: String) -> Self::Failure;
}

/// `Math.round(ms / 1000)`.
pub fn seconds(ms: i64) -> i64 {
    num::round_i64(ms as f64 / 1000.0)
}

/// Run one install step: abort-aware, bounded by `timeout_ms` (0 = no own bound), and any failure answered as the installer's error for that step.
pub async fn step<S: InstallStep, T>(name: S, timeout_ms: i64, signal: &AbortSignal, body: impl AsyncFnOnce(AbortSignal) -> Result<T>) -> Result<T> {
    let timeout = (timeout_ms > 0).then(|| AbortSignal::timeout(timeout_ms));
    let bounded = timeout.as_ref().map_or_else(|| signal.clone(), |timeout| AbortSignal::any(&[signal.clone(), timeout.clone()]));
    let result = if signal.aborted() { Err(Error::new("cancelled")) } else { body(bounded).await };
    result.map_err(|error| {
        if error.is::<S::Failure>() {
            return error;
        }
        let message = if signal.aborted() {
            "cancelled".to_owned()
        } else if timeout.is_some_and(|timeout| timeout.aborted()) {
            format!("timed out after {}s", seconds(timeout_ms))
        } else {
            error.message().to_owned()
        };
        name.failure(message).into()
    })
}

/// Runs `tar` (the daemon's own env when `env` is `None`); a failure answers its first line of stderr.
pub async fn run_tar(args: &[&str], cwd: &str, env: Option<Env>, signal: AbortSignal) -> Result<()> {
    let options = ExecFileOptions { cwd: Some(cwd.to_owned()), env, signal: Some(signal), max_buffer: Some(4 * 1024 * 1024), ..Default::default() };
    let Err(error) = exec_file("tar", args, options).await else { return Ok(()) };
    // What `spawn` threw: `execFile`'s callback never runs.
    let Some(failed) = error.downcast_ref::<ExecException>() else { return Err(error) };
    let detail = re!(r"\r?\n").split(str16::trim(&failed.stderr)).first().copied().unwrap_or_default();
    Err(Error::new(format!("tar failed: {}", if detail.is_empty() { error.message() } else { detail })))
}
