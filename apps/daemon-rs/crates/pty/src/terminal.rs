//! Port of node-pty's `unixTerminal.ts` and `terminal.ts`.
use crate::fork::{self, Forked};
use rt_core::error::system_error;
use rt_core::events::{Emitter, Subscription};
use rt_core::{Env, Error, Result, env};
use rt_fs::string_decoder::StringDecoder;
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::io;
use std::os::fd::{AsRawFd, OwnedFd, RawFd};
use std::rc::Rc;
use std::time::Duration;
use tokio::io::unix::AsyncFd;
use tokio::sync::{Notify, mpsc};

const DEFAULT_COLS: i64 = 80;
const DEFAULT_ROWS: i64 = 24;
const DEFAULT_FILE: &str = "sh";
const DEFAULT_NAME: &str = "xterm";
/// How long the terminal may stay open once its process has exited: a background process can hold it for ever.
const DESTROY_SOCKET_TIMEOUT_MS: u64 = 200;

/// `encoding`: whether the terminal's line discipline is told that its input is UTF-8.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Encoding {
    #[default]
    Utf8,
    /// `encoding: null`. Listen with [`IPty::on_buffer`].
    Null,
}

/// The options of [`spawn`]. An empty string or a 0 counts as absent, as in JavaScript.
#[derive(Clone, Debug, Default)]
pub struct IPtyForkOptions {
    /// `TERM`. Absent: the environment's `TERM`, else `xterm`.
    pub name: Option<String>,
    /// Absent: 80.
    pub cols: Option<i64>,
    /// Absent: 24.
    pub rows: Option<i64>,
    /// Absent: the daemon's.
    pub cwd: Option<String>,
    /// The child's whole environment, to which `PWD` and `TERM` are added. Absent: the daemon's (`rt::env`), without
    /// what names the multiplexer or terminal it runs in (`TMUX`, `STY`, `COLUMNS`, …).
    pub env: Option<Env>,
    pub encoding: Encoding,
}

/// How the process ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IExitEvent {
    /// 0 when a signal ended it.
    pub exit_code: i64,
    /// The signal's number; 0 when it exited by itself.
    pub signal: i64,
}

enum Child {
    Exited(IExitEvent),
    /// [`DESTROY_SOCKET_TIMEOUT_MS`] have passed since.
    Overdue,
}

/// A running pseudo-terminal. Cloning shares it.
#[derive(Clone)]
pub struct IPty(Rc<Inner>);

struct Inner {
    pid: i32,
    file: String,
    pts_name: String,
    cols: Cell<i64>,
    rows: Cell<i64>,
    /// `None` once the terminal is closed; the descriptor closes with it.
    master: RefCell<Option<Rc<AsyncFd<OwnedFd>>>>,
    /// The process was waited for: its pid may be another's by now.
    reaped: Cell<bool>,
    paused: Cell<bool>,
    resumed: Notify,
    destroyed: Cell<bool>,
    destroy: Notify,
    /// Input the kernel has not taken yet, with how much of the first piece it has.
    writes: RefCell<VecDeque<Vec<u8>>>,
    written: Cell<usize>,
    queued: Notify,
    data: Emitter<String>,
    buffer: Emitter<Vec<u8>>,
    exit: Emitter<IExitEvent>,
}

impl std::fmt::Debug for IPty {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("IPty").field("pid", &self.0.pid).field("file", &self.0.file).finish_non_exhaustive()
    }
}

/// `spawn(file, args, options)`: runs `file` (looked up in the CHILD's `PATH`) on a new terminal. Fails only when no terminal
/// or process can be made: a `file` or `cwd` that does not exist is reported on the terminal, and the exit code is 1.
pub fn spawn(file: &str, args: &[String], options: IPtyForkOptions) -> Result<IPty> {
    let given = |s: Option<String>| s.filter(|s| !s.is_empty());
    let file = if file.is_empty() { DEFAULT_FILE } else { file };
    let cols = options.cols.filter(|n| *n != 0).unwrap_or(DEFAULT_COLS);
    let rows = options.rows.filter(|n| *n != 0).unwrap_or(DEFAULT_ROWS);
    let mut env = options.env.unwrap_or_else(sanitized_env);
    let cwd = match given(options.cwd) {
        Some(cwd) => cwd,
        None => std::env::current_dir()?.to_string_lossy().into_owned(),
    };
    env.insert("PWD".into(), cwd.clone());
    let name = given(options.name).or_else(|| given(env.get("TERM").cloned())).unwrap_or_else(|| DEFAULT_NAME.into());
    env.insert("TERM".into(), name);
    let env: Vec<String> = env.iter().map(|(k, v)| format!("{k}={v}")).collect();

    let Forked { master, pid, pts_name } = fork::fork(file, args, &env, &cwd, cols, rows, options.encoding == Encoding::Utf8)?;
    let (exited, child) = mpsc::unbounded_channel();
    // A thread of its own, as in node-pty: it blocks for as long as the process lives. Its delay is real time even
    // where a test has stopped the event loop's clock.
    std::thread::Builder::new().name("pty-wait".into()).stack_size(64 * 1024).spawn(move || {
        if exited.send(Child::Exited(fork::wait(pid))).is_ok() {
            std::thread::sleep(Duration::from_millis(DESTROY_SOCKET_TIMEOUT_MS));
            let _ = exited.send(Child::Overdue);
        }
    })?;
    // SAFETY: an `OwnedFd` stays the same open descriptor for as long as the `AsyncFd` owns it.
    let master = Rc::new(unsafe { AsyncFd::register(master) }.map_err(io::Error::from)?);
    let inner = Rc::new(Inner {
        pid,
        file: file.to_owned(),
        pts_name,
        cols: Cell::new(cols),
        rows: Cell::new(rows),
        master: RefCell::new(Some(master.clone())),
        reaped: Cell::new(false),
        paused: Cell::new(false),
        resumed: Notify::new(),
        destroyed: Cell::new(false),
        destroy: Notify::new(),
        writes: RefCell::default(),
        written: Cell::new(0),
        queued: Notify::new(),
        data: Emitter::new(),
        buffer: Emitter::new(),
        exit: Emitter::new(),
    });
    tokio::task::spawn_local(inner.clone().drive(master, child));
    Ok(IPty(inner))
}

/// `process.env` without what would make the child believe it runs inside the daemon's own terminal.
fn sanitized_env() -> Env {
    let mut env = env::all();
    for name in ["TMUX", "TMUX_PANE", "STY", "WINDOW", "WINDOWID", "TERMCAP", "COLUMNS", "LINES"] {
        env.shift_remove(name);
    }
    env
}

impl IPty {
    /// Each piece of output, decoded as UTF-8; a character split between two reads arrives whole in the later one.
    pub fn on_data(&self, f: impl Fn(&str) + 'static) -> Subscription {
        self.0.data.on(move |text| f(text))
    }
    /// Each piece of output as the bytes read (what `onData` gives with `encoding: null`).
    pub fn on_buffer(&self, f: impl Fn(&[u8]) + 'static) -> Subscription {
        self.0.buffer.on(move |bytes| f(bytes))
    }
    /// Once, when the process has exited and its output has been delivered (or 200 ms later, if another process still
    /// holds the terminal; that one is then hung up on).
    pub fn on_exit(&self, f: impl Fn(&IExitEvent) + 'static) -> Subscription {
        self.0.exit.on(f)
    }
    /// Types `data` into the terminal: a `&str` or bytes. Queued, never blocks; ignored once the terminal is closed.
    pub fn write(&self, data: impl AsRef<[u8]>) {
        let data = data.as_ref();
        if !data.is_empty() && self.0.master.borrow().is_some() && !self.0.destroyed.get() {
            self.0.writes.borrow_mut().push_back(data.to_vec());
            self.0.queued.notify_one();
        }
    }
    /// Sets the size and raises SIGWINCH. Fails for a size that is not positive, and once the terminal is closed.
    pub fn resize(&self, cols: i64, rows: i64) -> Result<()> {
        if cols <= 0 || rows <= 0 {
            return Err(Error::new("resizing must be done using positive cols and rows"));
        }
        fork::resize(self.fd(), cols, rows)?;
        self.0.cols.set(cols);
        self.0.rows.set(rows);
        Ok(())
    }
    /// Signals the process (not its children); `None` is SIGHUP. Does nothing when it is gone.
    pub fn kill(&self, signal: Option<i32>) {
        if !self.0.reaped.get() {
            // SAFETY: the process is not reaped, so the pid is still its own.
            unsafe { libc::kill(self.0.pid, signal.unwrap_or(libc::SIGHUP)) };
        }
    }
    /// Closes the terminal, drops pending input and sends SIGHUP. `on_exit` still fires.
    pub fn destroy(&self) {
        self.0.destroyed.set(true);
        self.0.destroy.notify_one();
    }
    /// Stops reading: the process blocks once the terminal's buffer is full.
    pub fn pause(&self) {
        self.0.paused.set(true);
    }
    /// Reads again.
    pub fn resume(&self) {
        self.0.paused.set(false);
        self.0.resumed.notify_one();
    }
    pub fn pid(&self) -> i32 {
        self.0.pid
    }
    pub fn cols(&self) -> i64 {
        self.0.cols.get()
    }
    pub fn rows(&self) -> i64 {
        self.0.rows.get()
    }
    /// The terminal device the process has, e.g. `/dev/pts/7`.
    pub fn pts_name(&self) -> &str {
        &self.0.pts_name
    }
    /// `pty.process`, the title: what runs in the foreground (Linux: its `argv[0]`; macOS: its command name), or the file
    /// that was spawned when that cannot be told.
    pub fn process(&self) -> String {
        fork::process(self.fd()).unwrap_or_else(|| self.0.file.clone())
    }
    /// The master's descriptor, or -1 (`EBADF` to whoever uses it) once it is closed.
    fn fd(&self) -> RawFd {
        self.0.master.borrow().as_ref().map_or(-1, |master| master.as_raw_fd())
    }
}

impl Inner {
    /// Moves input and output until the terminal closes, then reports the exit.
    async fn drive(self: Rc<Self>, master: Rc<AsyncFd<OwnedFd>>, mut child: mpsc::UnboundedReceiver<Child>) {
        let mut exit = None;
        let mut decoder = StringDecoder::new();
        let mut chunk = vec![0; 64 * 1024];
        loop {
            // Input goes before output, or a process that never stops printing could not be interrupted. It cannot
            // starve the output: the kernel's input buffer is small.
            tokio::select! {
                biased;
                () = self.destroy.notified() => break,
                Some(event) = child.recv() => match event {
                    Child::Exited(event) => {
                        self.reaped.set(true);
                        exit = Some(event);
                    }
                    Child::Overdue => break,
                },
                () = self.write_some(&master) => {}
                read = self.read_some(&master, &mut chunk) => match read {
                    Ok(0) => {
                        self.emit_text(decoder.end());
                        break;
                    }
                    Ok(n) => {
                        self.buffer.emit(&chunk[..n].to_vec());
                        self.emit_text(decoder.write(&chunk[..n]));
                        // Whatever else is due gets its turn between two pieces.
                        tokio::task::yield_now().await;
                    }
                    // Linux's way of saying that no process has the terminal open any more.
                    Err(e) if e.raw_os_error() == Some(libc::EIO) => break,
                    Err(e) => {
                        rt_core::tick::uncaught(&system_error(e.raw_os_error().unwrap_or(0), "read", None, None));
                        break;
                    }
                },
            }
        }
        self.master.take();
        drop(master);
        if self.destroyed.get() {
            self.writes.take();
            IPty(self.clone()).kill(None);
        } else if !self.writes.take().is_empty() {
            report_write_error(libc::EBADF);
        }
        while exit.is_none() {
            match child.recv().await {
                Some(Child::Exited(event)) => exit = Some(event),
                Some(Child::Overdue) => {}
                None => return,
            }
        }
        self.reaped.set(true);
        if let Some(event) = exit {
            self.exit.emit(&event);
        }
    }

    fn emit_text(&self, text: String) {
        if !text.is_empty() {
            self.data.emit(&text);
        }
    }

    /// One read. Losing the race in `select!` loses no output: nothing is awaited after the read itself.
    async fn read_some(&self, master: &AsyncFd<OwnedFd>, chunk: &mut [u8]) -> io::Result<usize> {
        loop {
            while self.paused.get() {
                self.resumed.notified().await;
            }
            let mut ready = master.readable().await?;
            // SAFETY: `chunk` outlives the call and its length is passed.
            let read = ready.try_io(|fd| check(unsafe { libc::read(fd.as_raw_fd(), chunk.as_mut_ptr().cast(), chunk.len()) }));
            match read {
                Ok(Err(e)) if e.kind() == io::ErrorKind::Interrupted => {}
                Ok(read) => return read,
                Err(_would_block) => {}
            }
        }
    }

    /// One write of the first queued piece, once there is one and the kernel has room.
    async fn write_some(&self, master: &AsyncFd<OwnedFd>) {
        loop {
            if self.writes.borrow().is_empty() {
                self.queued.notified().await;
                continue;
            }
            let Ok(mut ready) = master.writable().await else { return };
            let mut writes = self.writes.borrow_mut();
            let Some(piece) = writes.front() else { continue };
            let rest = &piece[self.written.get()..];
            // SAFETY: `rest` outlives the call and its length is passed.
            match ready.try_io(|fd| check(unsafe { libc::write(fd.as_raw_fd(), rest.as_ptr().cast(), rest.len()) })) {
                Ok(Ok(n)) => {
                    self.written.set(self.written.get() + n);
                    if self.written.get() >= piece.len() {
                        self.written.set(0);
                        writes.pop_front();
                    }
                    return;
                }
                Ok(Err(e)) if e.kind() == io::ErrorKind::Interrupted => {}
                Ok(Err(e)) => {
                    writes.clear();
                    self.written.set(0);
                    report_write_error(e.raw_os_error().unwrap_or(0));
                    return;
                }
                Err(_would_block) => {}
            }
        }
    }
}

fn check(n: isize) -> io::Result<usize> {
    usize::try_from(n).map_err(|_| io::Error::last_os_error())
}

/// `console.error('Unhandled pty write error', err)`.
fn report_write_error(errno: i32) {
    let e = system_error(errno, "write", None, None);
    let (message, code) = (e.message(), e.code().unwrap_or_default());
    eprintln!("Unhandled pty write error [Error: {message}] {{\n  errno: {},\n  code: '{code}',\n  syscall: 'write'\n}}", -errno);
}
