//! `spawn` and `ChildProcess`.
use super::options::{SpawnOptions, Stdio, check_timeout, normalize};
use super::signal::{SIGTERM, Signal, raw_kill};
use super::sys::{ChildFd, ExitStatus, errno_of, exited, launch, sigchld, stdio_pair};
use crate::errors::errno_exception;
use crate::net::{Socket, SocketOptions};
use rt_core::abort::node_abort_error;
use rt_core::events::{Emitter, Subscription};
use rt_core::promise::{Deferred, Promise};
use rt_core::time::set_timeout;
use rt_core::tick::uncaught;
use rt_core::{Error, Result, next_tick};
use rt_fs::stream::{Readable, Writable};
use std::cell::{Cell, RefCell};
use std::ops::Deref;
use std::os::fd::AsRawFd;
use std::rc::{Rc, Weak};

/// The events, apart from the streams: a stream's `close` listener may hold these without a cycle.
#[derive(Default)]
struct Events {
    spawn: Emitter<()>,
    exit: Emitter<ExitStatus>,
    close: Emitter<ExitStatus>,
    error: Emitter<Error>,
    spawned: Cell<bool>,
    /// How it ended, once `exit` (or the error of a failed start) was emitted.
    ended: Cell<Option<ExitStatus>>,
    closed: Cell<bool>,
    /// What `close` waits for: the exit and each output pipe.
    waits: Cell<usize>,
}
impl Events {
    fn error(&self, e: &Error) {
        if !self.error.emit(e) {
            uncaught(e);
        }
    }
    fn maybe_close(&self) {
        self.waits.set(self.waits.get().saturating_sub(1));
        if self.waits.get() == 0 {
            self.close(self.ended.get().unwrap_or(ExitStatus { code: None, signal: None }));
        }
    }
    fn close(&self, status: ExitStatus) {
        if self.closed.replace(true) {
            return;
        }
        self.close.emit(&status);
        // Nothing comes after `close`: listeners that hold the child let go of it.
        self.spawn.remove_all();
        self.exit.remove_all();
        self.close.remove_all();
        self.error.remove_all();
    }
}

enum Handle {
    Pid(i32),
    Fake(Rc<dyn Fn(Signal) -> bool>),
}

/// The fields of a [`ChildProcess`], reached through its `Deref`.
pub struct ChildFields {
    /// `None` when it did not start.
    pub pid: Option<i64>,
    /// The program really started (the shell, with `shell`).
    pub spawnfile: String,
    /// `argv`, the program's name first.
    pub spawnargs: Vec<String>,
    /// `None` when stdin is not a pipe.
    pub stdin: Option<Writable>,
    /// `None` when stdout is not a pipe.
    pub stdout: Option<Readable>,
    /// `None` when stderr is not a pipe.
    pub stderr: Option<Readable>,
    /// Every descriptor's pipe; from 3 on they are duplex. Empty for a child made with [`ChildProcess::from_parts`].
    pub stdio: Vec<Option<Socket>>,
    handle: RefCell<Option<Handle>>,
    events: Rc<Events>,
    killed: Cell<bool>,
    exit_code: Cell<Option<i64>>,
    signal_code: Cell<Option<Signal>>,
}

/// `ChildProcess`: a cheap handle, `pid`, `stdin`, `stdout`, `stderr` and `stdio` are its fields. Dropping every handle
/// neither kills nor forgets the child: it is reaped and its events still come.
///
/// Events, in Node's order: `spawn`; then `exit` once it ended; then `close` once every output pipe closed too (a
/// grandchild may keep one open). A program that cannot start gives `error` (`spawn x ENOENT`) and then `close(-2, null)`,
/// without `exit`. An `error` no one listens to goes to `rt::uncaught`.
#[derive(Clone)]
pub struct ChildProcess(Rc<ChildFields>);
impl Deref for ChildProcess {
    type Target = ChildFields;
    fn deref(&self) -> &ChildFields {
        &self.0
    }
}
impl std::fmt::Debug for ChildProcess {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "ChildProcess {{ pid: {:?}, spawnfile: {:?} }}", self.pid, self.spawnfile)
    }
}

/// What a test's fake child, or a remote process shown as a local one, is made of.
#[derive(Default)]
pub struct ChildParts {
    pub pid: Option<i64>,
    pub spawnfile: String,
    pub spawnargs: Vec<String>,
    pub stdin: Option<Writable>,
    pub stdout: Option<Readable>,
    pub stderr: Option<Readable>,
    /// Answers `kill(signal)`; `true` marks the child `killed`. `None` answers `true`.
    pub kill: Option<Rc<dyn Fn(Signal) -> bool>>,
}

/// `spawn(file, args, options)`. `Err` is what Node throws at once (a NUL byte, `spawn ENOTDIR` for a bad `cwd`,
/// `spawn EPERM`, `spawn E2BIG`); a missing or non-executable program is an `error` event instead.
pub fn spawn(file: &str, args: &[impl AsRef<str>], options: SpawnOptions) -> Result<ChildProcess> {
    let args: Vec<String> = args.iter().map(|a| a.as_ref().to_string()).collect();
    // An empty `cwd` is none here; `spawnSync` tries it and fails.
    let cwd = options.cwd.as_deref().filter(|c| !c.is_empty());
    let mut n = normalize(file, &args, cwd, options.env.as_ref(), &options.shell, options.argv0.as_deref())?;
    check_timeout(options.timeout)?;
    n.launch.detached = options.detached;
    n.launch.uid = options.uid;
    n.launch.gid = options.gid;
    let spawnargs = std::iter::once(options.argv0.clone().unwrap_or_else(|| n.file.clone())).chain(n.args.iter().cloned()).collect();
    let mut pipes = vec![];
    let mut theirs = vec![];
    let mut early = None;
    for (i, s) in options.stdio.list().iter().enumerate() {
        let (ours, fd) = match s {
            Stdio::Pipe => match stdio_pair() {
                Ok((ours, child)) => {
                    let fd = child.as_raw_fd();
                    theirs.push(child);
                    (Some(ours), ChildFd::Fd(fd))
                }
                Err(e) => {
                    early.get_or_insert(errno_of(e));
                    break;
                }
            },
            Stdio::Ignore => (None, ChildFd::Ignore),
            Stdio::Inherit => (None, ChildFd::Fd(i as i32)),
            Stdio::Fd(fd) => (None, ChildFd::Fd(*fd)),
        };
        pipes.push(ours);
        n.launch.stdio.push(fd);
    }
    // Taken before the child exists: its end cannot be missed.
    let started = early.map_or_else(|| sigchld().map_err(errno_of), Err).and_then(|chld| launch(&n.launch).map(|pid| (pid, chld)));
    drop(theirs);
    if let Err(errno) = started
        && !matches!(errno, libc::EACCES | libc::EAGAIN | libc::EMFILE | libc::ENFILE | libc::ENOENT)
    {
        return Err(errno_exception(errno, "spawn"));
    }
    if matches!(started, Err(libc::EMFILE | libc::ENFILE)) {
        pipes.clear();
    }
    let events = Rc::new(Events::default());
    events.waits.set(1);
    let mut stdio = vec![];
    for (i, pipe) in pipes.into_iter().enumerate() {
        let socket = pipe.and_then(|p| tokio::net::UnixStream::from_std(p).ok()).map(|p| Socket::from_stream(p, SocketOptions { no_readable: i == 0, ..Default::default() }));
        if let (Some(s), true) = (&socket, i > 0) {
            events.waits.set(events.waits.get() + 1);
            let events = events.clone();
            s.once_close(move || events.maybe_close());
        }
        stdio.push(socket);
    }
    let one = |i: usize| stdio.get(i).cloned().flatten();
    let child = ChildProcess(Rc::new(ChildFields {
        pid: started.as_ref().ok().map(|(pid, _)| *pid as i64),
        spawnfile: n.file,
        spawnargs,
        stdin: one(0).map(Into::into),
        stdout: one(1).map(Into::into),
        stderr: one(2).map(Into::into),
        stdio,
        handle: RefCell::new(started.as_ref().ok().map(|(pid, _)| Handle::Pid(*pid))),
        events,
        killed: Cell::new(false),
        exit_code: Cell::new(None),
        signal_code: Cell::new(None),
    }));
    match started {
        Ok((pid, chld)) => {
            let c = child.clone();
            next_tick(move || {
                c.emit_spawn();
            });
            let c = child.clone();
            tokio::task::spawn_local(async move {
                // The guard leaves with the handle: a reaped pid is never signalled.
                let status = exited(pid, chld).await;
                c.0.handle.borrow_mut().take();
                // libuv handles SIGCHLD last in a poll: output already in the pipes is read, and heard, before `exit`.
                // Each yield polls the I/O driver once and runs what it woke.
                for _ in 0..4 {
                    tokio::task::yield_now().await;
                }
                c.ended(status, None);
            });
        }
        Err(errno) => {
            let c = child.clone();
            next_tick(move || {
                let e = errno_exception(errno, &format!("spawn {}", c.spawnfile)).with_prop("path", c.spawnfile.as_str()).with_prop("spawnargs", c.spawnargs.get(1..).unwrap_or_default().to_vec());
                c.ended(ExitStatus { code: Some(-errno as i64), signal: None }, Some(e));
            });
        }
    }
    let kill_signal = options.kill_signal.unwrap_or(SIGTERM);
    if options.timeout > 0 {
        let weak = Rc::downgrade(&child.0);
        let timer = set_timeout(options.timeout, move || {
            if let Some(c) = weak.upgrade() {
                ChildProcess(c).kill(kill_signal);
            }
        });
        child.once_close(move |_, _| timer.clear());
    }
    if let Some(signal) = options.signal {
        let abort = move |c: &Weak<ChildFields>, reason: Option<Error>| {
            if let Some(c) = c.upgrade().map(ChildProcess)
                && c.kill(kill_signal)
            {
                c.0.events.error(&node_abort_error(reason));
            }
        };
        let weak = Rc::downgrade(&child.0);
        if signal.aborted() {
            next_tick(move || abort(&weak, signal.reason()));
        } else {
            let id = signal.on_abort(move |reason| abort(&weak, Some(reason.clone())));
            // Node leaves it on a child that never started; its kill then does nothing.
            child.once_close({
                let signal = signal.clone();
                move |_, _| signal.off(id)
            });
            child.once_exit(move |_, _| signal.off(id));
        }
    }
    Ok(child)
}

impl ChildProcess {
    /// A child that is not a local process: a test's fake, or a remote one. Its owner emits the events.
    pub fn from_parts(p: ChildParts) -> Self {
        Self(Rc::new(ChildFields {
            pid: p.pid,
            spawnfile: p.spawnfile,
            spawnargs: p.spawnargs,
            stdin: p.stdin,
            stdout: p.stdout,
            stderr: p.stderr,
            stdio: vec![],
            handle: RefCell::new(Some(Handle::Fake(p.kill.unwrap_or_else(|| Rc::new(|_| true))))),
            events: Rc::default(),
            killed: Cell::new(false),
            exit_code: Cell::new(None),
            signal_code: Cell::new(None),
        }))
    }
    /// `onexit`: `exit` (or `error`), then the untouched output is drained so that its pipes can close.
    fn ended(&self, status: ExitStatus, error: Option<Error>) {
        self.record(status);
        if let Some(s) = &self.stdin {
            s.destroy();
        }
        self.events.ended.set(Some(status));
        match &error {
            Some(e) => self.events.error(e),
            None => {
                self.events.exit.emit(&status);
            }
        }
        let c = self.clone();
        next_tick(move || {
            for s in c.stdio.iter().flatten().filter(|s| s.readable()) {
                s.resume();
            }
        });
        self.events.maybe_close();
    }
    fn record(&self, status: ExitStatus) {
        self.signal_code.set(status.signal);
        if status.signal.is_none() {
            self.exit_code.set(status.code);
        }
    }

    /// `child.stdin!`: a destroyed stream when it is not a pipe.
    pub fn stdin(&self) -> Writable {
        self.stdin.clone().unwrap_or_else(|| {
            let w = Writable::null();
            w.destroy();
            w
        })
    }
    /// `child.stdout!`: a destroyed stream when it is not a pipe.
    pub fn stdout(&self) -> Readable {
        self.stdout.clone().unwrap_or_else(gone)
    }
    /// `child.stderr!`: a destroyed stream when it is not a pipe.
    pub fn stderr(&self) -> Readable {
        self.stderr.clone().unwrap_or_else(gone)
    }
    /// `child.exitCode`: `None` while it runs or when a signal ended it; `-2` when it did not start (ENOENT).
    pub fn exit_code(&self) -> Option<i64> {
        self.exit_code.get()
    }
    /// `child.signalCode`.
    pub fn signal_code(&self) -> Option<Signal> {
        self.signal_code.get()
    }
    /// `child.exitCode === null && child.signalCode === null`.
    pub fn is_running(&self) -> bool {
        self.exit_code().is_none() && self.signal_code().is_none()
    }
    /// `child.killed`: a `kill` was delivered, not that it ended.
    pub fn killed(&self) -> bool {
        self.killed.get()
    }
    /// `child.kill(signal)`; TS's `kill()` is `kill(SIGTERM)`. `false` once it ended. `kill EPERM` is an `error` event.
    pub fn kill(&self, signal: impl Into<Signal>) -> bool {
        let signal = signal.into();
        let target = match &*self.handle.borrow() {
            None => return false,
            Some(Handle::Fake(f)) => Ok(f.clone()),
            Some(Handle::Pid(pid)) => Err(*pid),
        };
        let sent = match target.map(|fake| fake(signal)) {
            Ok(sent) => sent,
            Err(pid) => match raw_kill(pid, signal.number()) {
                0 => true,
                libc::ESRCH => false,
                errno => {
                    self.events.error(&errno_exception(errno, "kill"));
                    false
                }
            },
        };
        if sent {
            self.killed.set(true);
        }
        sent
    }
    /// `ref()`: nothing to do here (the process exits explicitly).
    pub fn ref_(&self) {}
    /// `unref()`: nothing to do here (the process exits explicitly).
    pub fn unref(&self) {}

    /// `on("spawn", f)`: it started.
    pub fn on_spawn(&self, f: impl Fn() + 'static) -> Subscription {
        self.events.spawn.on(move |_| f())
    }
    /// `once("spawn", f)`.
    pub fn once_spawn(&self, f: impl Fn() + 'static) -> Subscription {
        self.events.spawn.once(move |_| f())
    }
    /// `on("error", f)`: could not start, could not be killed, or its abort signal fired.
    pub fn on_error(&self, f: impl Fn(&Error) + 'static) -> Subscription {
        self.events.error.on(f)
    }
    /// `once("error", f)`.
    pub fn once_error(&self, f: impl Fn(&Error) + 'static) -> Subscription {
        self.events.error.once(f)
    }
    /// `on("exit", (code, signal) => …)`: it ended; output may still be coming.
    pub fn on_exit(&self, f: impl Fn(Option<i64>, Option<Signal>) + 'static) -> Subscription {
        self.events.exit.on(move |s| f(s.code, s.signal))
    }
    /// `once("exit", (code, signal) => …)`.
    pub fn once_exit(&self, f: impl Fn(Option<i64>, Option<Signal>) + 'static) -> Subscription {
        self.events.exit.once(move |s| f(s.code, s.signal))
    }
    /// `on("close", (code, signal) => …)`: it ended and all of its output was read.
    pub fn on_close(&self, f: impl Fn(Option<i64>, Option<Signal>) + 'static) -> Subscription {
        self.events.close.on(move |s| f(s.code, s.signal))
    }
    /// `once("close", (code, signal) => …)`.
    pub fn once_close(&self, f: impl Fn(Option<i64>, Option<Signal>) + 'static) -> Subscription {
        self.events.close.once(move |s| f(s.code, s.signal))
    }
    /// `once(child, "spawn")`: rejects with an `error` that comes first. Settled at once for a child that already did.
    pub fn spawned(&self) -> Promise<Result<()>> {
        if self.events.spawned.get() {
            return Promise::resolved(Ok(()));
        }
        self.race(&self.events.spawn, |_| ())
    }
    /// `once(child, "exit")`: rejects with an `error` that comes first. Settled at once for a child that already ended.
    pub fn exited(&self) -> Promise<Result<ExitStatus>> {
        match self.events.ended.get() {
            Some(s) => Promise::resolved(Ok(s)),
            None => self.race(&self.events.exit, |s| *s),
        }
    }
    /// `once(child, "close")`: rejects with an `error` that comes first. Settled at once for a child that already closed.
    pub fn close_event(&self) -> Promise<Result<ExitStatus>> {
        match self.events.ended.get() {
            Some(s) if self.closed() => Promise::resolved(Ok(s)),
            _ => self.race(&self.events.close, |s| *s),
        }
    }
    /// `close` was emitted.
    pub fn closed(&self) -> bool {
        self.events.closed.get()
    }
    fn race<E: 'static, T: Clone + 'static>(&self, event: &Emitter<E>, pick: impl Fn(&E) -> T + 'static) -> Promise<Result<T>> {
        let d = Deferred::new();
        let promise = d.promise();
        let subs: Rc<RefCell<Vec<Subscription>>> = Rc::default();
        let (ok, both) = (d.clone(), subs.clone());
        let a = event.once(move |e| {
            ok.resolve(Ok(pick(e)));
            both.take().iter().for_each(Subscription::off);
        });
        let both = subs.clone();
        let b = self.events.error.once(move |e| {
            d.reject(e.clone());
            both.take().iter().for_each(Subscription::off);
        });
        *subs.borrow_mut() = vec![a, b];
        promise
    }

    /// `emit("spawn")`, for a child from [`from_parts`](Self::from_parts).
    pub fn emit_spawn(&self) {
        self.events.spawned.set(true);
        self.events.spawn.emit(&());
    }
    /// `emit("error", error)`.
    pub fn emit_error(&self, error: Error) {
        self.events.error(&error);
    }
    /// Sets `exitCode` / `signalCode` and emits `exit`, for a child from [`from_parts`](Self::from_parts).
    pub fn emit_exit(&self, code: Option<i64>, signal: Option<Signal>) {
        let status = ExitStatus { code, signal };
        self.record(status);
        self.events.ended.set(Some(status));
        self.events.exit.emit(&status);
    }
    /// Sets `exitCode` / `signalCode` and emits `close` (once), for a child from [`from_parts`](Self::from_parts).
    pub fn emit_close(&self, code: Option<i64>, signal: Option<Signal>) {
        let status = ExitStatus { code, signal };
        self.record(status);
        self.events.ended.set(Some(status));
        self.events.close(status);
    }
}
fn gone() -> Readable {
    let r = Readable::manual();
    r.destroy();
    r
}
