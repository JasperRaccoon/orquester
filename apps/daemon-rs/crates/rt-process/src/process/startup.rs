//! What node does to its process before the first line of the script runs.
use rt_core::assets;

/// The binary's `main` calls it first, before any other thread exists. As node does:
/// - the soft limit of open files goes up to the hard one. systemd starts a service with 1024, and children inherit it;
/// - no signal is blocked, and one the parent ignored (`nohup`) has its default action again. `SIGPIPE` and `SIGXFSZ` are ignored: the write
///   fails instead. So is `SIGUSR1`, which opens node's debugger and never ends it. Children start with every default action;
/// - [`exec_path`](super::exec_path) and the assets directory are settled: an update may move the release under a running daemon.
pub fn startup() {
    raise_open_files();
    // SAFETY: plain calls on zeroed structs of this frame; no handler is installed.
    unsafe {
        let mut none: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut none);
        libc::pthread_sigmask(libc::SIG_SETMASK, &none, std::ptr::null_mut());
        for signal in 1..32 {
            if [libc::SIGPIPE, libc::SIGXFSZ, libc::SIGUSR1].contains(&signal) {
                libc::signal(signal, libc::SIG_IGN);
                continue;
            }
            // Only what is ignored: Rust's own SIGSEGV handler reports a stack overflow.
            let mut now: libc::sigaction = std::mem::zeroed();
            if libc::sigaction(signal, std::ptr::null(), &mut now) == 0 && now.sa_sigaction == libc::SIG_IGN {
                libc::signal(signal, libc::SIG_DFL);
            }
        }
    }
    super::exec_path();
    assets::root();
}

fn raise_open_files() {
    let mut limit = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
    // SAFETY: `limit` outlives the calls.
    if unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) } != 0 || limit.rlim_cur == limit.rlim_max {
        return;
    }
    // Without a hard limit the kernel's own is not told (macOS): search for it.
    let (mut min, mut max) = if limit.rlim_max == libc::RLIM_INFINITY { (limit.rlim_cur, 1 << 20) } else { (limit.rlim_max, limit.rlim_max) };
    loop {
        limit.rlim_cur = min + max.saturating_sub(min) / 2;
        // SAFETY: as above.
        if unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &limit) } != 0 {
            max = limit.rlim_cur;
        } else {
            min = limit.rlim_cur;
        }
        if min + 1 >= max {
            return;
        }
    }
}
