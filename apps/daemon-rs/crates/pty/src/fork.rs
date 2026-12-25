//! What node-pty's `pty.cc` does: the fork, the resize, the foreground process's name and the wait for the exit.
use crate::IExitEvent;
use rt_core::{Error, Result};
use std::ffi::{CStr, CString, c_char, c_int};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::ptr;

pub(crate) struct Forked {
    pub master: OwnedFd,
    pub pid: i32,
    /// The slave's path, `/dev/pts/7`.
    pub pts_name: String,
}

#[cfg(target_os = "macos")]
const FORK_FAILED: &str = "posix_spawnp failed.";
#[cfg(not(target_os = "macos"))]
const FORK_FAILED: &str = "forkpty(3) failed.";

/// A C API reads a string up to its first NUL.
fn c_string(s: &str) -> CString {
    CString::new(s.split('\0').next().unwrap_or("")).unwrap_or_default()
}

/// Pointers to `strings`, ending in a null one.
fn pointers(strings: &[CString]) -> Vec<*const c_char> {
    strings.iter().map(|s| s.as_ptr()).chain([ptr::null()]).collect()
}

fn window(cols: i64, rows: i64) -> libc::winsize {
    // `ws_col = Int32Value()`: the low bits.
    libc::winsize { ws_col: cols as u16, ws_row: rows as u16, ws_xpixel: 0, ws_ypixel: 0 }
}

/// The line discipline node-pty gives a terminal.
fn discipline(utf8: bool) -> libc::termios {
    // SAFETY: an all-zero termios is a valid value.
    let mut t: libc::termios = unsafe { std::mem::zeroed() };
    t.c_iflag = libc::ICRNL | libc::IXON | libc::IXANY | libc::IMAXBEL | libc::BRKINT;
    if utf8 {
        t.c_iflag |= libc::IUTF8;
    }
    t.c_oflag = libc::OPOST | libc::ONLCR;
    t.c_cflag = libc::CREAD | libc::CS8 | libc::HUPCL;
    t.c_lflag = libc::ICANON | libc::ISIG | libc::IEXTEN | libc::ECHO | libc::ECHOE | libc::ECHOK | libc::ECHOKE | libc::ECHOCTL;
    let keys = [
        (libc::VEOF, 4),
        (libc::VEOL, 0xff),
        (libc::VEOL2, 0xff),
        (libc::VERASE, 0x7f),
        (libc::VWERASE, 23),
        (libc::VKILL, 21),
        (libc::VREPRINT, 18),
        (libc::VINTR, 3),
        (libc::VQUIT, 0x1c),
        (libc::VSUSP, 26),
        (libc::VSTART, 17),
        (libc::VSTOP, 19),
        (libc::VLNEXT, 22),
        (libc::VDISCARD, 15),
        (libc::VMIN, 1),
        (libc::VTIME, 0),
        #[cfg(target_os = "macos")]
        (libc::VDSUSP, 25),
        #[cfg(target_os = "macos")]
        (libc::VSTATUS, 20),
    ];
    for (key, value) in keys {
        t.c_cc[key] = value;
    }
    // SAFETY: `t` is a valid termios.
    unsafe {
        libc::cfsetispeed(&mut t, libc::B38400);
        libc::cfsetospeed(&mut t, libc::B38400);
    }
    t
}

fn cloexec(fd: RawFd) {
    // SAFETY: `fcntl` on any number is safe.
    unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) };
}

/// `openpty(3)`, but with neither end leaking into the processes the daemon starts (node-pty's master does; a leaked
/// one keeps a dead terminal's children from being hung up).
fn open_pair(termios: &libc::termios, size: &libc::winsize) -> Option<(OwnedFd, OwnedFd, String)> {
    #[cfg(target_os = "linux")]
    const FLAGS: c_int = libc::O_RDWR | libc::O_NOCTTY | libc::O_CLOEXEC;
    #[cfg(not(target_os = "linux"))]
    const FLAGS: c_int = libc::O_RDWR | libc::O_NOCTTY;
    // SAFETY: every descriptor is checked before it is owned, and the name buffer outlives the calls that fill and read it.
    unsafe {
        let master = libc::posix_openpt(FLAGS);
        if master < 0 {
            return None;
        }
        let master = OwnedFd::from_raw_fd(master);
        let fd = master.as_raw_fd();
        cloexec(fd);
        let mut name = [0 as c_char; 128];
        if libc::grantpt(fd) != 0 || libc::unlockpt(fd) != 0 {
            return None;
        }
        #[cfg(target_os = "macos")]
        let named = libc::ioctl(fd, libc::TIOCPTYGNAME as _, name.as_mut_ptr());
        #[cfg(not(target_os = "macos"))]
        let named = libc::ptsname_r(fd, name.as_mut_ptr(), name.len());
        if named != 0 {
            return None;
        }
        let slave = libc::open(name.as_ptr(), FLAGS);
        if slave < 0 {
            return None;
        }
        let slave = OwnedFd::from_raw_fd(slave);
        cloexec(slave.as_raw_fd());
        libc::tcsetattr(slave.as_raw_fd(), libc::TCSANOW, termios);
        libc::ioctl(slave.as_raw_fd(), libc::TIOCSWINSZ, ptr::from_ref(size));
        Some((master, slave, CStr::from_ptr(name.as_ptr()).to_string_lossy().into_owned()))
    }
}

/// `pty.fork(file, args, env, cwd, cols, rows, utf8)`. A missing `cwd` or `file` is not an error here: as in node-pty the
/// child says so on its terminal and exits with 1.
pub(crate) fn fork(file: &str, args: &[String], env: &[String], cwd: &str, cols: i64, rows: i64, utf8: bool) -> Result<Forked> {
    let argv: Vec<CString> = std::iter::once(file).chain(args.iter().map(String::as_str)).map(c_string).collect();
    let envp: Vec<CString> = env.iter().map(|pair| c_string(pair)).collect();
    let (argv, envp, cwd) = (pointers(&argv), pointers(&envp), c_string(cwd));
    let failed = || Error::new(FORK_FAILED);
    let (master, slave, pts_name) = open_pair(&discipline(utf8), &window(cols, rows)).ok_or_else(failed)?;
    // SAFETY: between the fork and the exec the child only calls async-signal-safe functions on memory prepared above.
    let pid = unsafe {
        // No handler of the daemon's may run in the child before it is reset.
        let (mut all, mut old) = std::mem::zeroed::<(libc::sigset_t, libc::sigset_t)>();
        libc::sigfillset(&mut all);
        libc::pthread_sigmask(libc::SIG_SETMASK, &all, &mut old);
        let pid = libc::fork();
        if pid == 0 {
            child(slave.as_raw_fd(), &old, &cwd, &argv, &envp);
        }
        libc::pthread_sigmask(libc::SIG_SETMASK, &old, ptr::null_mut());
        pid
    };
    drop(slave);
    if pid < 0 {
        return Err(failed());
    }
    // SAFETY: `master` is an open descriptor.
    let nonblocking = unsafe {
        let flags = libc::fcntl(master.as_raw_fd(), libc::F_GETFL, 0);
        flags != -1 && libc::fcntl(master.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK) != -1
    };
    if !nonblocking {
        return Err(Error::new("Could not set master fd to nonblocking."));
    }
    Ok(Forked { master, pid, pts_name })
}

/// The forked child: never returns.
///
/// # Safety
/// Only after a fork, with every signal blocked, `argv` and `envp` ending in null, and nothing here may allocate or lock.
unsafe fn child(slave: RawFd, mask: &libc::sigset_t, cwd: &CStr, argv: &[*const c_char], envp: &[*const c_char]) -> ! {
    // SAFETY: the caller's contract.
    unsafe {
        if libc::login_tty(slave) != 0 {
            libc::_exit(1);
        }
        let mut action: libc::sigaction = std::mem::zeroed();
        action.sa_sigaction = libc::SIG_DFL;
        libc::sigemptyset(&mut action.sa_mask);
        for signal in 1..NSIG {
            libc::sigaction(signal, &action, ptr::null_mut());
        }
        libc::pthread_sigmask(libc::SIG_SETMASK, mask, ptr::null_mut());
        // node-pty spawns with POSIX_SPAWN_CLOEXEC_DEFAULT there.
        #[cfg(target_os = "macos")]
        for fd in 3..libc::getdtablesize() {
            libc::close(fd);
        }
        if !cwd.is_empty() && libc::chdir(cwd.as_ptr()) == -1 {
            fail(b"chdir(2) failed.");
        }
        // `execvp` looks `file` up in the new environment's PATH, not in the daemon's.
        *environ() = envp.as_ptr();
        libc::execvp(argv[0], argv.as_ptr());
        fail(b"execvp(3) failed.")
    }
}

#[cfg(target_os = "macos")]
const NSIG: c_int = 32;
#[cfg(not(target_os = "macos"))]
const NSIG: c_int = 65;

#[cfg(target_os = "macos")]
unsafe fn environ() -> *mut *const *const c_char {
    unsafe extern "C" {
        fn _NSGetEnviron() -> *mut *const *const c_char;
    }
    // SAFETY: always callable.
    unsafe { _NSGetEnviron() }
}
#[cfg(not(target_os = "macos"))]
unsafe fn environ() -> *mut *const *const c_char {
    unsafe extern "C" {
        static mut environ: *const *const c_char;
    }
    &raw mut environ
}

/// `perror(what); _exit(1)` into the terminal. On macOS node-pty's spawn-helper says nothing.
///
/// # Safety
/// As [`child`].
unsafe fn fail(what: &[u8]) -> ! {
    // SAFETY: the caller's contract; the buffer outlives the calls.
    unsafe {
        #[cfg(not(target_os = "macos"))]
        {
            let errno = *libc::__errno_location();
            let mut text = [0 as c_char; 128];
            libc::strerror_r(errno, text.as_mut_ptr(), text.len());
            let text = CStr::from_ptr(text.as_ptr()).to_bytes();
            for part in [what, b": ", text, b"\n"] {
                libc::write(2, part.as_ptr().cast(), part.len());
            }
        }
        let _ = what;
        libc::_exit(1)
    }
}

/// `pty.resize(fd, cols, rows)`.
pub(crate) fn resize(fd: RawFd, cols: i64, rows: i64) -> Result<()> {
    let size = window(cols, rows);
    // SAFETY: `size` outlives the call; a bad descriptor is an error like any other.
    if unsafe { libc::ioctl(fd, libc::TIOCSWINSZ, ptr::from_ref(&size)) } != -1 {
        return Ok(());
    }
    Err(Error::new(match std::io::Error::last_os_error().raw_os_error() {
        Some(libc::EBADF) => "ioctl(2) failed, EBADF",
        Some(libc::EFAULT) => "ioctl(2) failed, EFAULT",
        Some(libc::EINVAL) => "ioctl(2) failed, EINVAL",
        Some(libc::ENOTTY) => "ioctl(2) failed, ENOTTY",
        _ => "ioctl(2) failed",
    }))
}

/// `pty.process(fd)`: `argv[0]` of the terminal's foreground process.
#[cfg(target_os = "linux")]
pub(crate) fn process(fd: RawFd) -> Option<String> {
    // SAFETY: a bad descriptor is an error like any other.
    let group = unsafe { libc::tcgetpgrp(fd) };
    let cmdline = (group != -1).then(|| std::fs::read(format!("/proc/{group}/cmdline")).ok()).flatten()?;
    let name = cmdline.split(|b| *b == 0).next().filter(|name| !name.is_empty())?;
    Some(String::from_utf8_lossy(name).into_owned())
}
/// `pty.process(fd)`: the command name of the terminal's foreground process.
#[cfg(target_os = "macos")]
pub(crate) fn process(fd: RawFd) -> Option<String> {
    let mut name = [0u8; 64];
    // SAFETY: a bad descriptor is an error like any other, and the length passed is the buffer's.
    let len = unsafe {
        let group = libc::tcgetpgrp(fd);
        if group == -1 {
            return None;
        }
        libc::proc_name(group, name.as_mut_ptr().cast(), name.len() as u32)
    };
    let name = name.get(..usize::try_from(len).ok()?)?;
    // `kp_proc.p_comm` holds MAXCOMLEN bytes.
    let name = String::from_utf8_lossy(&name[..name.len().min(16)]).into_owned();
    (!name.is_empty() && name != "kernel_task").then_some(name)
}

/// Blocks until `pid` exits, and reaps it.
pub(crate) fn wait(pid: i32) -> IExitEvent {
    let mut status = 0;
    // SAFETY: `status` outlives the call. ECHILD (something else reaped it) leaves the status 0, as in node-pty.
    while unsafe { libc::waitpid(pid, &mut status, 0) } == -1 && std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {}
    IExitEvent {
        exit_code: if libc::WIFEXITED(status) { libc::WEXITSTATUS(status).into() } else { 0 },
        signal: if libc::WIFSIGNALED(status) { libc::WTERMSIG(status).into() } else { 0 },
    }
}
