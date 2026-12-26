//! Port of apps/daemon/src/machines/pairing/runner.ts
//!
//! The process seam of pairing over SSH: every `ssh` run goes through a [`SshProcessRunner`], so tests drive the whole flow with a fake. The real one
//! spawns the binary directly (never a shell), feeds `input` on stdin and keeps bounded output.
use rt::process::{SIGKILL, SpawnOptions, spawn};
use rt::time::set_timeout;
use rt::{Deferred, LocalBoxFuture, Promise, Result, str16};
use std::cell::{Cell, RefCell};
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
    Rc::new(|file, args, options| Box::pin(async move { run(&file, &args, options)?.await }))
}

fn keep_tail(current: &RefCell<String>, chunk: &str) {
    let next = current.take() + chunk;
    let kept = if str16::len(&next) > MAX_OUTPUT_CHARS { str16::slice_from(&next, -(MAX_OUTPUT_CHARS as i64)).into_owned() } else { next };
    current.replace(kept);
}

fn run(file: &str, args: &[String], options: SshRunOptions) -> Result<Promise<Result<SshRunResult>>> {
    // C locale: classification reads OpenSSH's English messages.
    let mut env = rt::env::all();
    env.insert("LC_ALL".to_owned(), "C".to_owned());
    let child = spawn(file, args, SpawnOptions { env: Some(env), ..Default::default() })?;
    let (stdout, stderr): (Rc<RefCell<String>>, Rc<RefCell<String>>) = Default::default();
    let timed_out = Rc::new(Cell::new(false));
    let settled = Deferred::<Result<SshRunResult>>::new();
    let (killed, process) = (timed_out.clone(), child.clone());
    let timer = set_timeout(options.timeout_ms, move || {
        killed.set(true);
        process.kill(SIGKILL);
    });
    let finish = {
        let (stdout, stderr, settled) = (stdout.clone(), stderr.clone(), settled.clone());
        Rc::new(move |code: Option<i64>, spawn_error: Option<String>| {
            if settled.is_settled() {
                return;
            }
            timer.clear();
            let (stdout, stderr) = (stdout.borrow().clone(), stderr.borrow().clone());
            settled.resolve(Ok(SshRunResult { code, stdout, stderr, timed_out: timed_out.get(), spawn_error }));
        })
    };
    child.stdout().on_text(move |chunk| keep_tail(&stdout, chunk));
    child.stderr().on_text(move |chunk| keep_tail(&stderr, chunk));
    let failed = finish.clone();
    child.once_error(move |error| failed(None, Some(error.code().unwrap_or(error.message()).to_owned())));
    child.once_close(move |code, _| finish(code, None));
    // The remote side may exit before reading everything (a refused login): not an error here.
    child.stdin().on_error(|_| {});
    child.stdin().end_with(options.input.unwrap_or_default());
    Ok(settled.promise())
}

#[cfg(test)]
#[path = "runner_test.rs"]
mod runner_test;
