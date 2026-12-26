//! The CLI's process as the query sees it: lines in, lines out, and how it ends.
use crate::errors::{aborted, classed};
use crate::process::SpawnedProcess;
use rt::abort::{AbortController, AbortSignal};
use rt::json::{self, Value};
use rt::process::{SIGKILL, SIGTERM, Signal};
use rt::promise::{Deferred, Promise};
use rt::stream::{Readable, Writable};
use rt::time::set_timeout;
use rt::{Error, Result};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// What a process has to end by itself once its stdin closed.
pub(crate) const GRACE_MS: i64 = 2000;
/// What it has after SIGTERM.
const KILL_MS: i64 = 5000;

/// Its stdin takes nothing any more.
pub(crate) fn unready() -> Error {
    Error::new("ProcessTransport is not ready for writing")
}

/// What the errors of a process speak of.
pub(crate) struct Program {
    pub path: String,
    pub script: bool,
    /// The end of its stderr, when this crate reads it.
    pub stderr_tail: Option<Box<dyn Fn() -> String>>,
}
impl Program {
    /// An `error` event, as thrown.
    fn error(&self, e: &Error) -> Error {
        let code = e.code().unwrap_or_default();
        let spawning = e.prop("syscall").and_then(Value::as_str).is_some_and(|s| s.starts_with("spawn"));
        let path = &self.path;
        let (name, message, telemetry, class) = if spawning && ["ENOENT", "EACCES"].contains(&code) {
            let exists = std::path::Path::new(path).exists();
            if self.script {
                (
                    "ReferenceError",
                    format!("Claude Code executable not found at {path}. Is options.pathToClaudeCodeExecutable set?"),
                    "Claude Code executable not found at the configured path",
                    "executable_not_found",
                )
            } else if exists {
                (
                    "ReferenceError",
                    format!("Claude Code native binary at {path} exists but failed to launch. This usually means the binary does not match this system's libc — e.g. spawning a musl-linked binary on a glibc Linux host fails because the musl dynamic loader (/lib/ld-musl-*) is missing. Specify a matching binary with options.pathToClaudeCodeExecutable."),
                    "Claude Code native binary exists at the configured path but failed to launch",
                    "executable_launch_failed",
                )
            } else {
                (
                    "ReferenceError",
                    format!("Claude Code native binary not found at {path}. Please ensure Claude Code is installed via native installer or specify a valid path with options.pathToClaudeCodeExecutable."),
                    "Claude Code native binary not found at the configured path",
                    "executable_not_found",
                )
            }
        } else {
            let (telemetry, class) = if spawning { ("Failed to spawn Claude Code process", "spawn_failed") } else { ("Claude Code process error", "process_error") };
            ("Error", format!("Failed to spawn Claude Code process: {}", e.message()), telemetry, class)
        };
        let telemetry = if code.is_empty() { telemetry.to_string() } else { format!("{telemetry} ({code})") };
        let error = classed(Error::named(name, message), &telemetry, class);
        if code.is_empty() { error } else { error.with_code(code) }
    }
    /// An exit that is a failure, as thrown.
    fn exit(&self, code: Option<i64>, signal: Option<Signal>) -> Option<Error> {
        let (message, class, key, value) = match (code, signal) {
            (Some(code), _) if code != 0 => (format!("Claude Code process exited with code {code}"), "process_exited_nonzero", "exitCode", Value::from(code)),
            (None, Some(signal)) => (format!("Claude Code process terminated by signal {}", signal.name()), "process_killed_by_signal", "signal", signal.name().into()),
            _ => return None,
        };
        let tail = self.stderr_tail.as_ref().map(|f| f()).filter(|t| !t.is_empty());
        let full = tail.map_or_else(|| message.clone(), |tail| format!("{message}. stderr: {tail}"));
        Some(classed(Error::new(full), &message, class).with_prop(key, value))
    }
}

/// `ProcessTransport`.
pub(crate) struct ProcessTransport {
    process: Rc<dyn SpawnedProcess>,
    pub stdin: Writable,
    pub stdout: Readable,
    program: Program,
    /// The caller's.
    signal: AbortSignal,
    on_abort: Cell<Option<u64>>,
    /// The process's.
    forwarded: AbortController,
    ready: Cell<bool>,
    closed: Cell<bool>,
    /// Its `exit` was told.
    exited: Cell<bool>,
    /// What an `exit` or an `error` of it is thrown as.
    outcome: RefCell<Option<Error>>,
    /// The `error` event, as it came.
    failed: Deferred<Error>,
    /// `exit` or `error` was told.
    gone: Deferred<()>,
}
impl ProcessTransport {
    pub fn new(process: Rc<dyn SpawnedProcess>, program: Program, signal: AbortSignal, forwarded: AbortController) -> Rc<Self> {
        let this = Rc::new(Self {
            stdin: process.stdin(),
            stdout: process.stdout(),
            process: process.clone(),
            program,
            signal: signal.clone(),
            on_abort: Cell::new(None),
            forwarded,
            ready: Cell::new(true),
            closed: Cell::new(false),
            exited: Cell::new(false),
            outcome: RefCell::new(None),
            failed: Deferred::new(),
            gone: Deferred::new(),
        });
        // Its failure to write shows as `destroyed`, and the exit says why.
        this.stdin.on_error(|_| {});
        let me = Rc::downgrade(&this);
        process.on_exit(Box::new(move |code, signal| {
            if let Some(me) = me.upgrade() {
                me.exit(code, signal);
            }
        }));
        let me = Rc::downgrade(&this);
        process.on_error(Box::new(move |e| {
            if let Some(me) = me.upgrade() {
                me.error(e);
            }
        }));
        // A CLI does not outlive this process.
        let child = process.clone();
        let hook = rt::process::on_exit(move |_| {
            if child.exit_code().is_none() && child.signal_code().is_none() {
                child.kill(SIGTERM);
            }
        });
        process.on_exit(Box::new(move |_, _| hook.off()));
        if signal.aborted() {
            this.abort();
        } else {
            let me = Rc::downgrade(&this);
            this.on_abort.set(Some(signal.on_abort(move |_| {
                if let Some(me) = me.upgrade() {
                    me.abort();
                }
            })));
        }
        this
    }
    fn running(&self) -> bool {
        self.process.exit_code().is_none() && self.process.signal_code().is_none()
    }
    fn exit(&self, code: Option<i64>, signal: Option<Signal>) {
        if !self.closed.get() {
            self.ready.set(false);
            self.exited.set(true);
            let error = if self.signal.aborted() {
                self.forwarded.abort();
                Some(aborted("Claude Code process aborted by user"))
            } else {
                self.program.exit(code, signal)
            };
            let mut outcome = self.outcome.borrow_mut();
            if outcome.is_none() {
                *outcome = error;
            }
        }
        self.gone.resolve(());
    }
    fn error(&self, e: &Error) {
        self.ready.set(false);
        let error = if self.signal.aborted() { aborted("Claude Code process aborted by user") } else { self.program.error(e) };
        self.outcome.replace(Some(error));
        self.failed.resolve(e.clone());
        self.gone.resolve(());
    }
    /// The caller aborted: stdin ends now, the process and what hangs on its signal in a while.
    fn abort(self: &Rc<Self>) {
        self.stdin.end();
        if self.exited.get() {
            self.forwarded.abort();
            return;
        }
        let me = self.clone();
        set_timeout(GRACE_MS, move || {
            if !me.process.killed() {
                me.terminate();
            }
            me.forwarded.abort();
        });
    }
    /// SIGTERM, and SIGKILL when that does not do.
    fn terminate(&self) {
        if !self.running() {
            return;
        }
        self.process.kill(SIGTERM);
        let process = self.process.clone();
        set_timeout(KILL_MS, move || {
            if process.exit_code().is_none() && process.signal_code().is_none() {
                process.kill(SIGKILL);
            }
        });
    }
    /// `close()`: ends stdin, and the process if it has not ended by itself in a while. It ends well, whatever its exit code.
    pub fn close(self: &Rc<Self>) {
        if self.closed.replace(true) {
            return;
        }
        self.ready.set(false);
        self.stdin.end();
        if self.running() {
            let me = self.clone();
            set_timeout(GRACE_MS, move || me.terminate());
        } else if let Some(id) = self.on_abort.take() {
            self.signal.off(id);
        }
    }
    /// Closes stdin: the CLI ends after what it is at.
    pub fn end_input(&self) {
        self.stdin.end();
    }
    /// Writes one line.
    pub fn write_json(&self, value: &Value) -> Result<()> {
        if self.signal.aborted() {
            return Err(aborted("Operation aborted"));
        }
        if !self.ready.get() {
            return Err(unready());
        }
        // Said to a CLI that was told there is nothing more: it is not sent.
        if self.stdin.writable_ended() {
            return Ok(());
        }
        if self.stdin.destroyed() {
            return Err(unready());
        }
        if self.process.killed() || !self.running() {
            return Err(Error::new("Cannot write to terminated process"));
        }
        self.stdin.write(json::stringify(value) + "\n");
        Ok(())
    }
    /// The process's `error` event.
    pub fn failed(&self) -> Promise<Error> {
        self.failed.promise()
    }
    /// It exited, or never ran.
    pub fn gone(&self) -> Promise<()> {
        self.gone.promise()
    }
    /// What it ended with, once all of its output was read: waits for its end.
    pub async fn outcome(&self) -> Result<()> {
        if !self.gone.is_settled() {
            self.gone().await;
            let outcome = self.outcome.borrow().clone();
            return match (self.failed.promise().peek(), outcome) {
                // An error that finds the reading done is thrown as it came.
                (Some(e), Some(o)) => Err(["telemetryMessage", "errorClass"].iter().fold(e, |e, key| match o.prop(key) {
                    Some(value) => e.with_prop(*key, value.clone()),
                    None => e,
                })),
                _ if self.signal.aborted() => Err(aborted("Operation aborted")),
                (_, outcome) => outcome.map_or(Ok(()), Err),
            };
        }
        self.outcome.borrow().clone().map_or(Ok(()), Err)
    }
}
