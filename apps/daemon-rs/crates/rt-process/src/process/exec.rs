//! `execFile` and `exec`: a child whose whole output is collected.
use super::child::{ChildProcess, spawn};
use super::options::{ExecFileOptions, MAX_BUFFER, Shell, SpawnOptions};
use super::signal::{SIGTERM, Signal};
use crate::errors::coded;
use rt_core::promise::{Deferred, Promise};
use rt_core::time::{Timer, set_timeout};
use rt_core::error::errno_code;
use rt_core::{Error, ErrorClass, Result};
use rt_fs::stream::Readable;
use serde_json::{Map, Value};
use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::pin::Pin;
use std::rc::Rc;
use std::task::{Context, Poll};

/// What `execFile` / `exec` (and their sync forms) reject with: `error.downcast_ref::<ExecException>()`.
/// `error.code()` is a system code (`ENOENT`, `ERR_CHILD_PROCESS_STDIO_MAXBUFFER`, `ABORT_ERR`); TS's numeric `error.code`
/// is `exit_code` (and `error.prop("code")`).
#[derive(Clone, Debug)]
pub struct ExecException {
    /// The error underneath: `Command failed: …`, `spawn x ENOENT`, an `AbortError`.
    pub base: Error,
    /// Numeric `error.code`; `error.status` of the sync forms.
    pub exit_code: Option<i64>,
    /// `execFile` killed it (`timeout`).
    pub killed: bool,
    /// The signal that ended it.
    pub signal: Option<Signal>,
    /// The file and its arguments, joined with spaces.
    pub cmd: Option<String>,
    pub stdout: String,
    pub stderr: String,
    /// Of the sync forms only.
    pub pid: Option<i64>,
}
impl ExecException {
    /// `Object.assign(new Error(message), { … })`: set the other fields on it.
    pub fn new(message: impl Into<String>) -> Self {
        Self { base: Error::new(message), exit_code: None, killed: false, signal: None, cmd: None, stdout: String::new(), stderr: String::new(), pid: None }
    }
}
impl ErrorClass for ExecException {
    fn name(&self) -> Cow<'static, str> {
        self.base.name().to_string().into()
    }
    fn message(&self) -> String {
        self.base.message().into()
    }
    fn code(&self) -> Option<String> {
        self.base.code().map(Into::into)
    }
    fn cause(&self) -> Option<Error> {
        self.base.cause().cloned()
    }
    fn is_node(&self) -> bool {
        self.base.is_node()
    }
    fn props(&self) -> Map<String, Value> {
        let mut p = self.base.props().clone();
        let mut set = |k: &str, v: Value| p.insert(k.into(), v);
        let signal = self.signal.map_or(Value::Null, |s| s.name().into());
        if let Some(pid) = self.pid {
            set("status", self.exit_code.into());
            set("signal", signal);
            set("pid", pid.into());
        } else if self.base.code().is_none() {
            set("code", self.exit_code.into());
            set("killed", self.killed.into());
            set("signal", signal);
        }
        if let Some(cmd) = &self.cmd {
            set("cmd", cmd.as_str().into());
        }
        set("stdout", self.stdout.as_str().into());
        set("stderr", self.stderr.as_str().into());
        p
    }
}

/// `{ stdout, stderr }`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ExecOutput {
    pub stdout: String,
    pub stderr: String,
}

/// A running `execFile`: await it for the output, use `child` for its stdin or to kill it. Dropping it changes nothing.
#[derive(Clone)]
pub struct ExecPromise {
    /// `None` when `spawn` itself threw: the promise is then rejected with that error.
    pub child: Option<ChildProcess>,
    done: Promise<Result<ExecOutput>>,
}
impl ExecPromise {
    /// The output's promise alone.
    pub fn promise(&self) -> Promise<Result<ExecOutput>> {
        self.done.clone()
    }
}
impl Future for ExecPromise {
    type Output = Result<ExecOutput>;
    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        Pin::new(&mut self.done).poll(cx)
    }
}

struct Run {
    child: ChildProcess,
    done: Deferred<Result<ExecOutput>>,
    file: String,
    args: Vec<String>,
    max: usize,
    kill_signal: Signal,
    out: RefCell<ExecOutput>,
    exited: Cell<bool>,
    killed: Cell<bool>,
    error: RefCell<Option<Error>>,
    timer: RefCell<Option<Timer>>,
}

/// `promisify(execFile)(file, args, options)`, and `execFile(file, args, options, callback)`. The output is UTF-8 text.
/// Rejects with an [`ExecException`] for a non-zero exit, a signal, a timeout or too much output.
pub fn exec_file(file: &str, args: &[impl AsRef<str>], options: ExecFileOptions) -> ExecPromise {
    let args: Vec<String> = args.iter().map(|a| a.as_ref().to_string()).collect();
    let done = Deferred::new();
    let promise = done.promise();
    let started = super::options::check_timeout(options.timeout).and_then(|()| {
        spawn(file, &args, SpawnOptions { cwd: options.cwd, env: options.env, shell: options.shell, signal: options.signal, uid: options.uid, gid: options.gid, ..Default::default() })
    });
    let child = match started {
        Ok(c) => c,
        Err(e) => {
            done.reject(e);
            return ExecPromise { child: None, done: promise };
        }
    };
    let run = Rc::new(Run {
        child: child.clone(),
        done,
        file: file.into(),
        args,
        max: options.max_buffer.unwrap_or(MAX_BUFFER),
        kill_signal: options.kill_signal.unwrap_or(SIGTERM),
        out: RefCell::default(),
        exited: Cell::new(false),
        killed: Cell::new(false),
        error: RefCell::default(),
        timer: RefCell::default(),
    });
    if options.timeout > 0 {
        let r = run.clone();
        *run.timer.borrow_mut() = Some(set_timeout(options.timeout, move || r.kill()));
    }
    run.collect(child.stdout.as_ref(), "stdout", |o| &mut o.stdout);
    run.collect(child.stderr.as_ref(), "stderr", |o| &mut o.stderr);
    let r = run.clone();
    child.on_close(move |code, signal| r.finish(code, signal));
    child.on_error(move |e| {
        *run.error.borrow_mut() = Some(e.clone());
        run.destroy_output();
        run.finish(None, None);
    });
    ExecPromise { child: Some(child), done: promise }
}
/// `promisify(exec)(command, options)`: through `/bin/sh -c`, or `options.shell`.
pub fn exec(command: &str, options: ExecFileOptions) -> ExecPromise {
    let shell = if options.shell == Shell::No { Shell::Default } else { options.shell.clone() };
    exec_file(command, &[] as &[&str], ExecFileOptions { shell, ..options })
}

impl Run {
    fn collect(self: &Rc<Self>, stream: Option<&Readable>, name: &'static str, side: fn(&mut ExecOutput) -> &mut String) {
        let Some(stream) = stream else { return };
        stream.set_encoding_utf8();
        let (run, total) = (Rc::downgrade(self), Cell::new(0usize));
        stream.on_text(move |chunk| {
            let Some(run) = run.upgrade() else { return };
            total.set(total.get() + chunk.len());
            if total.get() <= run.max {
                side(&mut run.out.borrow_mut()).push_str(chunk);
                return;
            }
            // Node counts bytes, then cuts at that many UTF-16 units.
            let room = run.max.saturating_sub(total.get() - chunk.len());
            let units: Vec<u16> = chunk.encode_utf16().take(room).collect();
            side(&mut run.out.borrow_mut()).push_str(&String::from_utf16_lossy(&units));
            *run.error.borrow_mut() = Some(coded("RangeError", "ERR_CHILD_PROCESS_STDIO_MAXBUFFER", format!("{name} maxBuffer length exceeded")));
            run.kill();
        });
    }
    fn destroy_output(&self) {
        for s in [&self.child.stdout, &self.child.stderr].into_iter().flatten() {
            s.destroy();
        }
    }
    fn kill(&self) {
        self.destroy_output();
        self.killed.set(true);
        self.child.kill(self.kill_signal);
    }
    fn finish(&self, code: Option<i64>, signal: Option<Signal>) {
        if self.exited.replace(true) {
            return;
        }
        if let Some(t) = self.timer.borrow_mut().take() {
            t.clear();
        }
        let out = self.out.take();
        let error = self.error.take();
        if error.is_none() && code == Some(0) && signal.is_none() {
            self.done.resolve(Ok(out));
            return;
        }
        let cmd = std::iter::once(self.file.as_str()).chain(self.args.iter().map(String::as_str)).collect::<Vec<_>>().join(" ");
        let failed = error.is_none();
        let mut base = error.unwrap_or_else(|| Error::new(format!("Command failed: {cmd}\n{}", out.stderr)));
        if let Some(name) = code.filter(|c| failed && *c < 0).and_then(|c| errno_code(-c as i32)) {
            base = base.with_code(name);
        }
        let e = ExecException {
            base,
            exit_code: code.filter(|c| failed && *c >= 0),
            killed: failed && (self.child.killed() || self.killed.get()),
            signal: signal.filter(|_| failed),
            cmd: Some(cmd),
            stdout: out.stdout,
            stderr: out.stderr,
            pid: None,
        };
        self.done.reject(e.into());
    }
}
