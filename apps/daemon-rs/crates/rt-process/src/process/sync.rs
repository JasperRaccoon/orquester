//! `spawnSync`, `execFileSync`, `execSync`: they block the event loop, as Node's do.
use super::exec::ExecException;
use super::info::stderr_write;
use super::options::{MAX_BUFFER, Shell, SpawnSyncOptions, Stdio, check_timeout, normalize};
use super::signal::{SIGKILL, SIGTERM, Signal, raw_kill};
use super::sys::{ChildFd, ExitStatus, errno_of, launch, stdio_pair, try_wait};
use crate::errors::errno_exception;
use rt_core::{Error, Result};
use std::io::{Read, Write};
use std::net::Shutdown;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::time::{Duration, Instant};

/// What `spawnSync` returns; it never throws for a child that could not start (`error` says why).
#[derive(Clone, Debug, Default)]
pub struct SpawnSyncReturns {
    /// 0 when it did not start.
    pub pid: i64,
    /// The exit code; `None` when a signal ended it or it did not start.
    pub status: Option<i64>,
    pub signal: Option<Signal>,
    /// Empty when stdout is not a pipe (`null` in Node).
    pub stdout: Vec<u8>,
    /// Empty when stderr is not a pipe (`null` in Node).
    pub stderr: Vec<u8>,
    /// `spawnSync x ENOENT`, `… ETIMEDOUT` (killed by `timeout`), `… ENOBUFS` (killed by `max_buffer`), `… EPIPE` (did not read its input).
    pub error: Option<Error>,
}
impl SpawnSyncReturns {
    /// `stdout` with `encoding: "utf8"`.
    pub fn stdout_text(&self) -> String {
        String::from_utf8_lossy(&self.stdout).into_owned()
    }
    /// `stderr` with `encoding: "utf8"`.
    pub fn stderr_text(&self) -> String {
        String::from_utf8_lossy(&self.stderr).into_owned()
    }
}

/// `spawnSync(file, args, options)`. `Err` only for arguments Node refuses (a NUL byte, an empty file).
pub fn spawn_sync(file: &str, args: &[impl AsRef<str>], options: SpawnSyncOptions) -> Result<SpawnSyncReturns> {
    let args: Vec<String> = args.iter().map(|a| a.as_ref().to_string()).collect();
    let n = normalize(file, &args, options.cwd.as_deref(), options.env.as_ref(), &options.shell, options.argv0.as_deref())?;
    check_timeout(options.timeout)?;
    let name = format!("spawnSync {}", n.file);
    let error = |errno: i32| errno_exception(errno, &name).with_prop("path", n.file.as_str()).with_prop("spawnargs", n.args.clone());
    let mut plan = n.launch;
    plan.uid = options.uid;
    plan.gid = options.gid;
    let mut stdio = options.stdio.list();
    if options.input.as_ref().is_some_and(|i| !i.is_empty()) {
        stdio[0] = Stdio::Pipe;
    }
    let mut pipes: Vec<Option<UnixStream>> = vec![];
    let mut theirs = vec![];
    for (i, s) in stdio.iter().enumerate() {
        let (ours, fd) = match s {
            Stdio::Pipe => match stdio_pair() {
                Ok((ours, child)) => {
                    let fd = child.as_raw_fd();
                    theirs.push(child);
                    (Some(ours), ChildFd::Fd(fd))
                }
                Err(e) => return Ok(SpawnSyncReturns { error: Some(error(errno_of(e))), ..Default::default() }),
            },
            Stdio::Ignore => (None, ChildFd::Ignore),
            Stdio::Inherit => (None, ChildFd::Fd(i as i32)),
            Stdio::Fd(fd) => (None, ChildFd::Fd(*fd)),
        };
        pipes.push(ours);
        plan.stdio.push(fd);
    }
    let pid = match launch(&plan) {
        Ok(pid) => pid,
        Err(errno) => return Ok(SpawnSyncReturns { error: Some(error(errno)), ..Default::default() }),
    };
    drop(theirs);
    let mut run = Run {
        pid,
        exit: None,
        out: vec![vec![]; pipes.len()],
        pipes,
        input: options.input.unwrap_or_default(),
        written: 0,
        buffered: 0,
        max_buffer: options.max_buffer.unwrap_or(MAX_BUFFER),
        kill_signal: options.kill_signal.unwrap_or(SIGTERM),
        deadline: (options.timeout > 0).then(|| Instant::now() + Duration::from_millis(options.timeout as u64)),
        killed: false,
        error: 0,
        pipe_error: 0,
    };
    let exit = run.finish();
    let errno = if run.error != 0 { run.error } else { run.pipe_error };
    let mut out = run.out.into_iter();
    out.next();
    Ok(SpawnSyncReturns {
        pid: pid as i64,
        status: exit.code,
        signal: exit.signal,
        stdout: out.next().unwrap_or_default(),
        stderr: out.next().unwrap_or_default(),
        error: (errno != 0).then(|| error(errno)),
    })
}

struct Run {
    pid: i32,
    exit: Option<ExitStatus>,
    pipes: Vec<Option<UnixStream>>,
    out: Vec<Vec<u8>>,
    input: Vec<u8>,
    written: usize,
    buffered: usize,
    max_buffer: usize,
    kill_signal: Signal,
    deadline: Option<Instant>,
    killed: bool,
    error: i32,
    pipe_error: i32,
}

impl Run {
    fn finish(&mut self) -> ExitStatus {
        // Readable when the child ends; without one (macOS) the loop looks every few milliseconds.
        let watch = pidfd(self.pid);
        self.write_input();
        loop {
            if self.exit.is_none() {
                self.exit = try_wait(self.pid);
            }
            if let Some(exit) = self.exit {
                self.deadline = None;
                if self.pipes.iter().all(Option::is_none) {
                    return exit;
                }
            }
            if self.deadline.is_some_and(|d| Instant::now() >= d) {
                self.kill(libc::ETIMEDOUT);
            }
            self.wait(watch.as_ref());
        }
    }

    fn wait(&mut self, watch: Option<&OwnedFd>) {
        let mut set: Vec<libc::pollfd> = vec![];
        let mut which = vec![];
        for (i, p) in self.pipes.iter().enumerate() {
            if let Some(p) = p {
                let write = if i == 0 && self.written < self.input.len() { libc::POLLOUT } else { 0 };
                let read = if i == 0 { 0 } else { libc::POLLIN };
                set.push(libc::pollfd { fd: p.as_raw_fd(), events: write | read, revents: 0 });
                which.push(i);
            }
        }
        if let Some(w) = watch.filter(|_| self.exit.is_none()) {
            set.push(libc::pollfd { fd: w.as_raw_fd(), events: libc::POLLIN, revents: 0 });
        }
        let mut wait = self.deadline.map(|d| d.saturating_duration_since(Instant::now()).as_millis() as i32 + 1).unwrap_or(-1);
        if watch.is_none() && self.exit.is_none() && !(0..=5).contains(&wait) {
            wait = 5;
        }
        if unsafe { libc::poll(set.as_mut_ptr(), set.len() as libc::nfds_t, wait) } <= 0 {
            return;
        }
        for (slot, i) in set.iter().zip(which) {
            if slot.revents == 0 {
                continue;
            }
            if i == 0 {
                self.write_input();
            } else {
                self.read(i);
            }
        }
    }

    fn write_input(&mut self) {
        let Some(Some(pipe)) = self.pipes.first() else { return };
        let mut pipe = pipe;
        while self.written < self.input.len() {
            match pipe.write(&self.input[self.written..]) {
                Ok(n) => self.written += n,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => return,
                Err(e) => {
                    self.pipe_error = errno_of(e);
                    break;
                }
            }
        }
        let _ = pipe.shutdown(Shutdown::Write);
        self.pipes[0] = None;
    }

    fn read(&mut self, i: usize) {
        let mut buffer = [0u8; 65536];
        let got = match &self.pipes[i] {
            Some(p) => (&*p).read(&mut buffer),
            None => return,
        };
        match got {
            Ok(0) => self.pipes[i] = None,
            Ok(n) => {
                self.out[i].extend_from_slice(&buffer[..n]);
                self.buffered += n;
                if self.max_buffer > 0 && self.buffered > self.max_buffer {
                    self.kill(libc::ENOBUFS);
                }
            }
            Err(e) if matches!(e.kind(), std::io::ErrorKind::Interrupted | std::io::ErrorKind::WouldBlock) => {}
            Err(e) => {
                // A child that ends with our input unread resets the pair: an end of output.
                if e.kind() != std::io::ErrorKind::ConnectionReset && self.pipe_error == 0 {
                    self.pipe_error = errno_of(e);
                }
                self.pipes[i] = None;
            }
        }
    }

    fn kill(&mut self, errno: i32) {
        if self.error == 0 {
            self.error = errno;
        }
        if std::mem::replace(&mut self.killed, true) {
            return;
        }
        if self.exit.is_none() {
            let r = raw_kill(self.pid, self.kill_signal.number());
            if r != 0 && r != libc::ESRCH {
                self.error = r;
                raw_kill(self.pid, SIGKILL.number());
            }
        }
        self.pipes.iter_mut().for_each(|p| *p = None);
        self.deadline = None;
    }
}

#[cfg(target_os = "linux")]
fn pidfd(pid: i32) -> Option<OwnedFd> {
    let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0) };
    (fd >= 0).then(|| unsafe { OwnedFd::from_raw_fd(fd as i32) })
}
#[cfg(not(target_os = "linux"))]
fn pidfd(_pid: i32) -> Option<OwnedFd> {
    None
}

fn exec_sync_bytes(file: &str, args: &[String], options: SpawnSyncOptions, shown: String) -> Result<Vec<u8>> {
    let inherit = options.stdio.0.is_empty();
    let r = spawn_sync(file, args, options)?;
    if inherit && !r.stderr.is_empty() {
        stderr_write(&r.stderr);
    }
    if r.error.is_none() && r.status == Some(0) {
        return Ok(r.stdout);
    }
    let (stdout, stderr) = (r.stdout_text(), r.stderr_text());
    let base = r.error.unwrap_or_else(|| {
        let tail = if stderr.is_empty() { String::new() } else { format!("\n{stderr}") };
        Error::new(format!("Command failed: {shown}{tail}"))
    });
    Err(ExecException { base, exit_code: r.status, killed: false, signal: r.signal, cmd: None, stdout, stderr, pid: Some(r.pid) }.into())
}

/// `execFileSync(file, args, { encoding: "utf8" })`: stdout. A failure is an [`ExecException`]:
/// `spawnSync x ENOENT`, or `Command failed: …`. Without a `stdio` option stderr is also written to ours.
pub fn exec_file_sync(file: &str, args: &[impl AsRef<str>], options: SpawnSyncOptions) -> Result<String> {
    exec_file_sync_bytes(file, args, options).map(|b| String::from_utf8_lossy(&b).into_owned())
}
/// `execFileSync(file, args)` without an encoding: stdout as bytes.
pub fn exec_file_sync_bytes(file: &str, args: &[impl AsRef<str>], options: SpawnSyncOptions) -> Result<Vec<u8>> {
    let args: Vec<String> = args.iter().map(|a| a.as_ref().to_string()).collect();
    let shown = std::iter::once(options.argv0.as_deref().unwrap_or(file)).chain(args.iter().map(String::as_str)).collect::<Vec<_>>().join(" ");
    exec_sync_bytes(file, &args, options, shown)
}
/// `execSync(command, { encoding: "utf8" })`: through `/bin/sh -c`.
pub fn exec_sync(command: &str, options: SpawnSyncOptions) -> Result<String> {
    let shell = if options.shell == Shell::No { Shell::Default } else { options.shell.clone() };
    exec_sync_bytes(command, &[], SpawnSyncOptions { shell, ..options }, command.into()).map(|b| String::from_utf8_lossy(&b).into_owned())
}
