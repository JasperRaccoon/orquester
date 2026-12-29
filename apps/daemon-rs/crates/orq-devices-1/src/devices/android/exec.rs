//! Port of apps/daemon/src/devices/android/exec.ts: run one host program without a shell (the device toolchain and the local
//! Android host). Output collected (capped), an optional line callback for progress, a timeout and an abort signal that end it
//! SIGTERM → SIGKILL. [`ExecFn`] is the seam tests replace with a fake.
use rt::abort::AbortSignal;
use rt::process::{SIGHUP, SIGINT, SIGKILL, SIGTERM, Signal, SpawnOptions, Stdio, spawn};
use rt::time::{Timer, set_timeout};
use rt::{Deferred, Env, LocalBoxFuture, str16};
use std::cell::{Cell, RefCell};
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
/// Between the SIGTERM and the SIGKILL of a program that must end.
pub const KILL_GRACE_MS: i64 = 5_000;

fn signal_number(signal: Signal) -> i64 {
    if [SIGHUP, SIGINT, SIGKILL, SIGTERM].contains(&signal) { i64::from(signal.number()) } else { 0 }
}

/// The end of `text`, at most [`OUTPUT_CAP`].
pub fn cap(text: String) -> String {
    // No more bytes than the cap: no more UTF-16 units either.
    if text.len() <= OUTPUT_CAP || str16::len(&text) <= OUTPUT_CAP {
        return text;
    }
    str16::slice_from(&text, -(OUTPUT_CAP as i64)).into_owned()
}

/// Split a growing buffer into complete lines (`\n` or `\r`; trimmed, empty ones skipped); returns the unfinished rest.
pub fn split_lines(buffer: &str, on_line: &dyn Fn(&str)) -> String {
    let mut start = 0;
    for (index, char) in buffer.bytes().enumerate() {
        if char == b'\n' || char == b'\r' {
            let line = str16::trim(&buffer[start..index]);
            if !line.is_empty() {
                on_line(line);
            }
            start = index + 1;
        }
    }
    buffer[start..].to_owned()
}

/// One running program.
#[derive(Default)]
struct Run {
    stdout: RefCell<String>,
    stderr: RefCell<String>,
    pending_out: RefCell<String>,
    pending_err: RefCell<String>,
    timed_out: Cell<bool>,
    timer: RefCell<Option<Timer>>,
    kill_timer: RefCell<Option<Timer>>,
    abort: RefCell<Option<(AbortSignal, u64)>>,
    on_line: Option<Rc<dyn Fn(&str)>>,
}
impl Run {
    fn collect(&self, kept: &RefCell<String>, pending: &RefCell<String>, chunk: &str) {
        let text = cap(kept.take() + chunk);
        kept.replace(text);
        if let Some(on_line) = &self.on_line {
            let rest = split_lines(&(pending.take() + chunk), &**on_line);
            pending.replace(rest);
        }
    }
    fn finish(&self, done: &Deferred<ExecResult>, exit_code: i64, stderr: String, timed_out: bool) {
        if done.is_settled() {
            return;
        }
        for timer in [&self.timer, &self.kill_timer] {
            if let Some(timer) = timer.take() {
                timer.clear();
            }
        }
        if let Some((signal, id)) = self.abort.take() {
            signal.off(id);
        }
        if let Some(on_line) = &self.on_line {
            for rest in [self.pending_out.take(), self.pending_err.take()] {
                let rest = str16::trim(&rest);
                if !rest.is_empty() {
                    on_line(rest);
                }
            }
        }
        done.resolve(ExecResult { exit_code, stdout: self.stdout.borrow().clone(), stderr, timed_out });
    }
}

/// `execFile`: the real [`ExecFn`]. The program runs to its end even if the future is dropped.
pub async fn exec_file(command: &str, args: &[String], options: ExecOptions) -> rt::Result<ExecResult> {
    if options.signal.as_ref().is_some_and(AbortSignal::aborted) {
        return Ok(ExecResult { exit_code: -1, stderr: "aborted".into(), ..Default::default() });
    }
    let child = spawn(
        command,
        args,
        SpawnOptions {
            env: options.env,
            cwd: options.cwd,
            stdio: [if options.input.is_some() { Stdio::Pipe } else { Stdio::Ignore }, Stdio::Pipe, Stdio::Pipe].into(),
            ..Default::default()
        },
    )?;
    let done = Deferred::new();
    let run = Rc::new(Run { on_line: options.on_line, ..Default::default() });
    let terminate: Rc<dyn Fn()> = Rc::new({
        let (child, run) = (child.clone(), Rc::downgrade(&run));
        move || {
            if !child.is_running() {
                return;
            }
            child.kill(SIGTERM);
            let Some(run) = run.upgrade() else { return };
            if run.kill_timer.borrow().is_none() {
                let child = child.clone();
                let timer = set_timeout(KILL_GRACE_MS, move || {
                    child.kill(SIGKILL);
                });
                run.kill_timer.replace(Some(timer.unref()));
            }
        }
    });
    if let Some(ms) = options.timeout_ms {
        let (weak, terminate) = (Rc::downgrade(&run), terminate.clone());
        let timer = set_timeout(ms, move || {
            if let Some(run) = weak.upgrade() {
                run.timed_out.set(true);
            }
            terminate();
        });
        run.timer.replace(Some(timer.unref()));
    }
    if let Some(signal) = options.signal {
        let id = signal.on_abort(move |_| terminate());
        run.abort.replace(Some((signal, id)));
    }
    let (stdout, stderr) = (child.stdout(), child.stderr());
    stdout.set_encoding_utf8();
    stderr.set_encoding_utf8();
    let r = run.clone();
    stdout.on_text(move |chunk| r.collect(&r.stdout, &r.pending_out, chunk));
    let r = run.clone();
    stderr.on_text(move |chunk| r.collect(&r.stderr, &r.pending_err, chunk));
    if let (Some(input), Some(stdin)) = (options.input, &child.stdin) {
        stdin.on_error(|_| {});
        stdin.end_with(input);
    }
    let (r, d) = (run.clone(), done.clone());
    child.on_error(move |error| {
        let stderr = Some(r.stderr.borrow().clone()).filter(|text| !text.is_empty()).unwrap_or_else(|| error.message().to_owned());
        r.finish(&d, -1, stderr, false);
    });
    let (r, d) = (run, done.clone());
    child.on_close(move |code, signal| {
        let exit_code = code.unwrap_or_else(|| signal.map_or(-1, |signal| 128 + signal_number(signal)));
        let stderr = r.stderr.borrow().clone();
        r.finish(&d, exit_code, stderr, r.timed_out.get());
    });
    Ok(done.promise().await)
}

/// [`exec_file`] as an [`ExecFn`].
pub fn exec_file_fn() -> ExecFn {
    Rc::new(|command, args, options| Box::pin(async move { exec_file(&command, &args, options).await }))
}

/// The last non-empty line of a result's output, for an error message (no secrets are printed by these tools); "" when it has
/// none.
pub fn last_line(result: &ExecResult) -> String {
    let output = format!("{}\n{}", result.stdout, result.stderr);
    output.split(['\r', '\n']).map(str16::trim).rfind(|line| !line.is_empty()).unwrap_or_default().to_owned()
}

/// Why a program failed: its last output line, else its exit code.
pub fn failure(result: &ExecResult) -> String {
    Some(last_line(result)).filter(|line| !line.is_empty()).unwrap_or_else(|| format!("exit {}", result.exit_code))
}

#[cfg(test)]
#[path = "exec_test.rs"]
mod exec_test;
