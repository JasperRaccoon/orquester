//! fork/exec exactly as libuv's `uv_spawn` does it, and reaping.
use super::options::Stdio;
use super::signal::Signal;
use std::ffi::CString;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::net::UnixStream;

/// What one descriptor of the child is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ChildFd {
    /// `/dev/null` for 0..=2; not opened above.
    Ignore,
    /// A duplicate of this descriptor of ours.
    Fd(RawFd),
}

pub(crate) struct Launch {
    pub file: CString,
    /// Including `argv[0]`.
    pub argv: Vec<CString>,
    pub cwd: Option<CString>,
    pub env: Vec<CString>,
    pub stdio: Vec<ChildFd>,
    pub detached: bool,
    pub uid: Option<u32>,
    pub gid: Option<u32>,
}

/// The pid, or the errno the child met before (or in) `exec`.
pub(crate) fn launch(l: &Launch) -> Result<i32, i32> {
    let argv = pointers(&l.argv);
    let env = pointers(&l.env);
    let mut fds: Vec<RawFd> = l
        .stdio
        .iter()
        .map(|s| match s {
            ChildFd::Ignore => -1,
            ChildFd::Fd(fd) => *fd,
        })
        .collect();
    let (report, child_report) = cloexec_pipe().map_err(errno_of)?;
    let pid = unsafe {
        // No handler of ours may run in the child between fork and exec.
        let mut all: libc::sigset_t = std::mem::zeroed();
        let mut old: libc::sigset_t = std::mem::zeroed();
        libc::sigfillset(&mut all);
        libc::pthread_sigmask(libc::SIG_SETMASK, &all, &mut old);
        let pid = libc::fork();
        if pid == 0 {
            child(l, &argv, &env, &mut fds, child_report.as_raw_fd());
        }
        let failed = (pid < 0).then(|| errno_of(io::Error::last_os_error()));
        libc::pthread_sigmask(libc::SIG_SETMASK, &old, std::ptr::null_mut());
        if let Some(errno) = failed {
            return Err(errno);
        }
        pid
    };
    drop(child_report);
    let mut errno = 0i32;
    loop {
        let n = unsafe { libc::read(report.as_raw_fd(), (&raw mut errno).cast(), size_of::<i32>()) };
        if n == size_of::<i32>() as isize {
            let mut status = 0;
            while unsafe { libc::waitpid(pid, &mut status, 0) } == -1 && errno_of(io::Error::last_os_error()) == libc::EINTR {}
            return Err(errno);
        }
        if n == -1 && errno_of(io::Error::last_os_error()) == libc::EINTR {
            continue;
        }
        return Ok(pid);
    }
}

fn pointers(v: &[CString]) -> Vec<*const libc::c_char> {
    v.iter().map(|s| s.as_ptr()).chain([std::ptr::null()]).collect()
}

/// After `fork`: async-signal-safe calls only, no allocation.
unsafe fn child(l: &Launch, argv: &[*const libc::c_char], env: &[*const libc::c_char], fds: &mut [RawFd], report: RawFd) -> ! {
    unsafe {
        let fail = || -> ! {
            let errno = *errno_location();
            libc::write(report, (&raw const errno).cast(), size_of::<i32>());
            libc::_exit(127)
        };
        for n in 1..32 {
            if n != libc::SIGKILL && n != libc::SIGSTOP {
                libc::signal(n, libc::SIG_DFL);
            }
        }
        if l.detached {
            libc::setsid();
        }
        let count = fds.len() as RawFd;
        // Low sources first: a later dup2 could replace them.
        for fd in 0..count {
            let from = fds[fd as usize];
            if from < 0 || from >= fd {
                continue;
            }
            let moved = libc::fcntl(from, libc::F_DUPFD_CLOEXEC, count);
            if moved == -1 {
                fail();
            }
            fds[fd as usize] = moved;
        }
        // Node keeps this pipe above the child's range; ours may sit inside it.
        let mut report = report;
        if report < count {
            report = libc::fcntl(report, libc::F_DUPFD_CLOEXEC, count);
        }
        let fail = || -> ! {
            let errno = *errno_location();
            libc::write(report, (&raw const errno).cast(), size_of::<i32>());
            libc::_exit(127)
        };
        for fd in 0..count {
            let mut from = fds[fd as usize];
            let mut close = -1;
            if from < 0 {
                if fd >= 3 {
                    continue;
                }
                libc::close(fd);
                from = libc::open(c"/dev/null".as_ptr(), if fd == 0 { libc::O_RDONLY } else { libc::O_RDWR });
                if from < 0 {
                    fail();
                }
                close = from;
            }
            let done = if fd == from {
                if close == -1 { libc::fcntl(fd, libc::F_SETFD, 0) } else { 0 }
            } else {
                libc::dup2(from, fd)
            };
            if done == -1 {
                fail();
            }
            if fd <= 2 && close == -1 {
                let flags = libc::fcntl(fd, libc::F_GETFL);
                libc::fcntl(fd, libc::F_SETFL, flags & !libc::O_NONBLOCK);
            }
            if close >= count {
                libc::close(close);
            }
        }
        if let Some(cwd) = &l.cwd
            && libc::chdir(cwd.as_ptr()) != 0
        {
            fail();
        }
        if l.uid.is_some() || l.gid.is_some() {
            // Drops root's other groups; fails harmlessly when not root.
            libc::setgroups(0, std::ptr::null());
        }
        if let Some(gid) = l.gid
            && libc::setgid(gid) != 0
        {
            fail();
        }
        if let Some(uid) = l.uid
            && libc::setuid(uid) != 0
        {
            fail();
        }
        // `execvp` then searches the child's own PATH, as libuv's does.
        set_environ(env.as_ptr());
        let mut none: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut none);
        libc::pthread_sigmask(libc::SIG_SETMASK, &none, std::ptr::null_mut());
        libc::execvp(l.file.as_ptr(), argv.as_ptr());
        fail()
    }
}

#[cfg(target_os = "linux")]
unsafe fn errno_location() -> *mut i32 {
    unsafe { libc::__errno_location() }
}
#[cfg(not(target_os = "linux"))]
unsafe fn errno_location() -> *mut i32 {
    unsafe { libc::__error() }
}
#[cfg(target_os = "macos")]
unsafe fn set_environ(env: *const *const libc::c_char) {
    unsafe { *libc::_NSGetEnviron() = env as *mut *mut libc::c_char }
}
#[cfg(not(target_os = "macos"))]
unsafe fn set_environ(env: *const *const libc::c_char) {
    unsafe extern "C" {
        static mut environ: *const *const libc::c_char;
    }
    unsafe { environ = env }
}

pub(crate) fn errno_of(e: io::Error) -> i32 {
    e.raw_os_error().unwrap_or(libc::EIO)
}

fn cloexec_pipe() -> io::Result<(OwnedFd, OwnedFd)> {
    let mut fds = [0; 2];
    #[cfg(target_os = "linux")]
    let r = unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) };
    #[cfg(not(target_os = "linux"))]
    let r = unsafe {
        let r = libc::pipe(fds.as_mut_ptr());
        if r == 0 {
            libc::fcntl(fds[0], libc::F_SETFD, libc::FD_CLOEXEC);
            libc::fcntl(fds[1], libc::F_SETFD, libc::FD_CLOEXEC);
        }
        r
    };
    if r != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) })
}

/// A stdio `"pipe"`: (ours, non-blocking; the child's). A socket pair, as libuv makes it: every
/// descriptor is duplex, and `/dev/stdout` cannot be reopened in the child.
fn stdio_pair() -> io::Result<(UnixStream, UnixStream)> {
    let (ours, theirs) = UnixStream::pair()?;
    ours.set_nonblocking(true)?;
    Ok((ours, theirs))
}

/// Opens a child's `stdio` into `launch`: our end of each entry (`None` when it is no pipe), the child's ends (to be kept
/// until it runs) and the errno of a pipe that could not be made, at which it stops.
pub(crate) fn open_stdio(stdio: &[Stdio], launch: &mut Launch) -> (Vec<Option<UnixStream>>, Vec<UnixStream>, Option<i32>) {
    let (mut pipes, mut theirs) = (vec![], vec![]);
    for (i, s) in stdio.iter().enumerate() {
        let (ours, fd) = match s {
            Stdio::Pipe => match stdio_pair() {
                Ok((ours, child)) => {
                    let fd = child.as_raw_fd();
                    theirs.push(child);
                    (Some(ours), ChildFd::Fd(fd))
                }
                Err(e) => return (pipes, theirs, Some(errno_of(e))),
            },
            Stdio::Ignore => (None, ChildFd::Ignore),
            Stdio::Inherit => (None, ChildFd::Fd(i as i32)),
            Stdio::Fd(fd) => (None, ChildFd::Fd(*fd)),
        };
        pipes.push(ours);
        launch.stdio.push(fd);
    }
    (pipes, theirs, None)
}

/// How a child ended: exactly one is set.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ExitStatus {
    /// The exit code, when it exited.
    pub code: Option<i64>,
    /// The signal that ended it.
    pub signal: Option<Signal>,
}
impl ExitStatus {
    pub(crate) fn from_wait(status: i32) -> Self {
        if libc::WIFSIGNALED(status) {
            Self { code: None, signal: Some(Signal::from(libc::WTERMSIG(status))) }
        } else {
            Self { code: Some(libc::WEXITSTATUS(status) as i64), signal: None }
        }
    }
}

/// `waitpid(pid, WNOHANG)`.
pub(crate) fn try_wait(pid: i32) -> Option<ExitStatus> {
    let mut status = 0;
    (unsafe { libc::waitpid(pid, &mut status, libc::WNOHANG) } == pid).then(|| ExitStatus::from_wait(status))
}

/// The SIGCHLD stream a later [`exited`] waits on. Take it BEFORE launching.
pub(crate) fn sigchld() -> io::Result<tokio::signal::unix::Signal> {
    tokio::signal::unix::signal(tokio::signal::unix::SignalKind::child())
}
/// Resolves once `pid` has ended, reaping it.
pub(crate) async fn exited(pid: i32, mut child: tokio::signal::unix::Signal) -> ExitStatus {
    loop {
        if let Some(s) = try_wait(pid) {
            return s;
        }
        if child.recv().await.is_none() {
            return std::future::pending().await;
        }
    }
}
