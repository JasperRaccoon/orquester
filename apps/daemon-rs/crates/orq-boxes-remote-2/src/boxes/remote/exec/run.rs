//! Port of apps/daemon/src/boxes/remote/exec/run.ts
//!
//! Run one command in a box and collect its output: the box twin of a promisified `execFile`. Callers that shell out on the host
//! (GitService's runner, the workflow project helpers) get the same contract back, so their parsing and error handling stay
//! unchanged:
//!
//! - `{ stdout, stderr }` on exit 0;
//! - a non-zero exit is a [`BoxRunError`] carrying the exit code, stdout and stderr;
//! - `timeout` kills the process (SIGTERM) and fails with `killed`;
//! - `max_buffer` (bytes, per stream, like execFile) kills the process once a stream passes it and fails with the code
//!   `ERR_CHILD_PROCESS_STDIO_MAXBUFFER`, carrying the output cut at the cap;
//! - a link drop ends a non-detached process with `SIGHUP` and fails the same way as a signal death.
//!
//! Paths: `cwd` is a HOST path (the box mirrors host paths) and is mapped with `host_to_box_path` here. Arguments are passed through
//! unchanged. Nothing about the command's env or output is logged.
use indexmap::IndexMap;
use orq_api_5::api_pkg::host_to_box_path;
use orq_boxes_1::boxes::contracts::{BoxConnection, BoxExecOptions, BoxProcess, BoxProcessExt};
use orq_boxes_client_1::boxes::client::mux::{BOX_DISCONNECTED, disconnected_error};
use rt::events::Subscription;
use rt::json::{Map, Value};
use rt::process::SIGTERM;
use rt::time::{Timer, set_timeout};
use rt::{Deferred, Error, ErrorClass, Result, buffer};
use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// Options of [`run_in_box`].
#[derive(Clone, Default)]
pub struct BoxRunOptions {
    /// Host path of the working directory; mapped to the box path.
    pub cwd: Option<String>,
    /// Merged over `orq-agent`'s own environment.
    pub env: Option<IndexMap<String, String>>,
    /// Kill the process after this many ms (SIGTERM), like execFile's `timeout`. 0 = none.
    pub timeout: Option<i64>,
    /// Per-stream output cap in bytes (default 64 MiB).
    pub max_buffer: Option<usize>,
}

/// What [`run_in_box`] answers. The same struct as the host's `execFile`, so a `GitRunner` can return it.
pub type BoxRunResult = rt::process::ExecOutput;

/// [`BoxRunError::code`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BoxRunErrorCode {
    /// The exit code.
    Exit(i64),
    /// A system or link code: `ENOENT`, `ERR_CHILD_PROCESS_STDIO_MAXBUFFER`, `BOX_NOT_CONNECTED`.
    Name(String),
}

/// The failure of [`run_in_box`]: what `execFile` rejects with. `error.code()` is a [`BoxRunErrorCode::Name`]; the numeric code is
/// `error.prop("code")`, as on an `rt::process::ExecException`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BoxRunError {
    pub message: String,
    pub code: Option<BoxRunErrorCode>,
    pub signal: Option<String>,
    pub killed: bool,
    pub stdout: String,
    pub stderr: String,
}
impl ErrorClass for BoxRunError {
    fn name(&self) -> Cow<'static, str> {
        "BoxRunError".into()
    }
    fn message(&self) -> String {
        self.message.clone()
    }
    fn code(&self) -> Option<String> {
        match &self.code {
            Some(BoxRunErrorCode::Name(name)) => Some(name.clone()),
            _ => None,
        }
    }
    fn props(&self) -> Map<String, Value> {
        let mut props = Map::new();
        match &self.code {
            Some(BoxRunErrorCode::Exit(code)) => {
                props.insert("code".into(), (*code).into());
            }
            Some(BoxRunErrorCode::Name(_)) => {}
            None => {
                props.insert("code".into(), Value::Null);
            }
        }
        props.insert("signal".into(), self.signal.clone().into());
        props.insert("killed".into(), self.killed.into());
        props.insert("stdout".into(), self.stdout.clone().into());
        props.insert("stderr".into(), self.stderr.clone().into());
        props
    }
    fn own_keys(&self) -> &'static [&'static str] {
        &["code", "signal", "killed", "stdout", "stderr", "name"]
    }
}

/// Whether a box process was given up on because the link dropped: it may be running in the box.
pub fn is_link_lost(error: &Error) -> bool {
    error.code() == Some(BOX_DISCONNECTED)
}

/// Returns once a box process is running; fails with its spawn error (or an exit before it ran), and with an [`is_link_lost`] error
/// when the link dropped before the box confirmed a detached one. Await it before anything else awaits: its listeners are attached
/// on the first poll.
///
/// `listen` runs within the spawn event: attach the listeners of what follows there, not after the await. JS resumes after
/// `await waitSpawned(proc)` before the link reports anything more; a task here may resume only after the exit of a short process.
pub async fn wait_spawned(proc: &dyn BoxProcess, listen: impl FnOnce() + 'static) -> Result<()> {
    if proc.pid().is_some() {
        listen();
        return Ok(());
    }
    let settled: Deferred<Result<()>> = Deferred::new();
    let listening: Rc<RefCell<Vec<Subscription>>> = Rc::default();
    let cleanup = {
        let listening = listening.clone();
        Rc::new(move || listening.take().iter().for_each(Subscription::off))
    };
    let (clean, spawned) = (cleanup.clone(), settled.clone());
    let listen = Cell::new(Some(listen));
    let on_spawn = proc.on_spawn(move || {
        clean();
        if let Some(listen) = listen.take() {
            listen();
        }
        spawned.resolve(Ok(()));
    });
    let (clean, failed) = (cleanup.clone(), settled.clone());
    let on_error = proc.on_error(move |error| {
        clean();
        failed.reject(error.clone());
    });
    let (clean, lost) = (cleanup.clone(), settled.clone());
    let on_detached = proc.on_detached(move || {
        clean();
        lost.reject(disconnected_error().into());
    });
    let ended = settled.clone();
    let on_exit = proc.on_exit(move |code, signal| {
        cleanup();
        let status = code.map_or_else(|| signal.unwrap_or("no status").to_owned(), |code| format!("exit {code}"));
        ended.reject(Error::new(format!("The process ended before it started ({status}).")));
    });
    listening.replace(vec![on_spawn, on_error, on_detached, on_exit]);
    settled.promise().await
}

const DEFAULT_MAX_BUFFER: usize = 64 * 1024 * 1024;

/// Collects one stream up to `cap` bytes; reports when it passed the cap.
struct CappedCollector {
    cap: usize,
    bytes: RefCell<Vec<u8>>,
    overflowed: Cell<bool>,
}
impl CappedCollector {
    fn new(cap: usize) -> Rc<Self> {
        Rc::new(Self { cap, bytes: RefCell::default(), overflowed: Cell::new(false) })
    }
    fn push(&self, chunk: &[u8]) -> bool {
        if self.overflowed.get() {
            return false;
        }
        let mut bytes = self.bytes.borrow_mut();
        let room = self.cap - bytes.len();
        if chunk.len() > room {
            bytes.extend_from_slice(&chunk[..room]);
            self.overflowed.set(true);
            return false;
        }
        bytes.extend_from_slice(chunk);
        true
    }
    fn text(&self) -> String {
        buffer::to_utf8(&self.bytes.borrow())
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum KilledBy {
    Timeout,
    MaxBuffer,
}

/// Run `file args…` in the box and collect stdout/stderr (see the module doc). Its own failure is a [`BoxRunError`]; what
/// `connection.exec` throws passes through.
pub async fn run_in_box(connection: &dyn BoxConnection, file: &str, args: &[impl AsRef<str>], options: BoxRunOptions) -> Result<BoxRunResult> {
    let cap = options.max_buffer.unwrap_or(DEFAULT_MAX_BUFFER);
    let (stdout, stderr) = (CappedCollector::new(cap), CappedCollector::new(cap));
    let killed_by: Rc<Cell<Option<KilledBy>>> = Rc::default();
    let settled: Deferred<Result<BoxRunResult>> = Deferred::new();
    let timer: Rc<RefCell<Option<Timer>>> = Rc::default();

    let child = connection.exec(BoxExecOptions {
        command: file.to_owned(),
        args: args.iter().map(|arg| arg.as_ref().to_owned()).collect(),
        cwd: options.cwd.as_deref().map(|cwd| host_to_box_path(&connection.paths(), cwd)).transpose()?,
        env: options.env,
        ..Default::default()
    })?;
    // Its own listeners reach the process through this, let go of once it ended.
    let running = Rc::new(RefCell::new(Some(child.clone())));

    let stop = {
        let (killed_by, running) = (killed_by.clone(), running.clone());
        Rc::new(move |reason: KilledBy| {
            if killed_by.get().is_some() {
                return;
            }
            killed_by.set(Some(reason));
            let child = running.borrow().clone();
            if let Some(child) = child {
                child.kill(Some(SIGTERM));
            }
        })
    };
    for (stream, collector) in [(child.stdout(), stdout.clone()), (child.stderr(), stderr.clone())] {
        let stop = stop.clone();
        stream.on_data(move |chunk| {
            if !collector.push(chunk) {
                stop(KilledBy::MaxBuffer);
            }
        });
    }
    let done = {
        let (settled, timer) = (settled.clone(), timer.clone());
        Rc::new(move |result: Result<BoxRunResult>| {
            if settled.is_settled() {
                return;
            }
            if let Some(timer) = timer.take() {
                timer.clear();
            }
            running.take();
            settled.resolve(result);
        })
    };
    let (fail, out, err) = (done.clone(), stdout.clone(), stderr.clone());
    child.on_error(move |error| {
        let code = match (error.code(), error.prop("code")) {
            (Some(code), _) => Some(BoxRunErrorCode::Name(code.to_owned())),
            (None, Some(Value::String(code))) => Some(BoxRunErrorCode::Name(code.clone())),
            (None, code) => code.and_then(rt::json::int).map(BoxRunErrorCode::Exit),
        };
        fail(Err(BoxRunError { message: error.message().to_owned(), code, signal: None, killed: false, stdout: out.text(), stderr: err.text() }.into()));
    });
    let (name, timeout) = (file.to_owned(), options.timeout);
    child.on_exit(move |code, signal| {
        let (stdout, stderr) = (stdout.text(), stderr.text());
        let signal = signal.map(str::to_owned);
        let error = match killed_by.get() {
            Some(KilledBy::MaxBuffer) => BoxRunError {
                message: format!("{name}: stdout maxBuffer length exceeded"),
                code: Some(BoxRunErrorCode::Name("ERR_CHILD_PROCESS_STDIO_MAXBUFFER".into())),
                signal,
                killed: true,
                stdout,
                stderr,
            },
            Some(KilledBy::Timeout) => BoxRunError {
                message: format!("{name} timed out after {} ms", timeout.unwrap_or_default()),
                code: None,
                signal: Some(signal.unwrap_or_else(|| "SIGTERM".into())),
                killed: true,
                stdout,
                stderr,
            },
            None if code == Some(0) => return done(Ok(BoxRunResult { stdout, stderr })),
            None => {
                let what = match code {
                    Some(code) => format!("exited with code {code}"),
                    None => format!("was killed by {}", signal.as_deref().unwrap_or("a signal")),
                };
                BoxRunError {
                    message: format!("Command failed in the box: {name} {what}"),
                    code: code.map(BoxRunErrorCode::Exit),
                    signal,
                    killed: false,
                    stdout,
                    stderr,
                }
            }
        };
        done(Err(error.into()));
    });

    if let Some(ms) = options.timeout.filter(|ms| *ms > 0) {
        timer.replace(Some(set_timeout(ms, move || stop(KilledBy::Timeout)).unref()));
    }

    // The process may exit before its stdin is closed; the exit tells the story.
    let stdin = child.stdin();
    stdin.on_error(|_| ());
    stdin.end();
    drop(child);
    settled.promise().await
}

#[cfg(test)]
#[path = "run_test.rs"]
pub(super) mod run_test;
