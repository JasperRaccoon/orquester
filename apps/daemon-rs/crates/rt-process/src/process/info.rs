//! `process.*` facts about this process.
use crate::errors::errno_exception;
use rt_core::events::{Emitter, Subscription};
use rt_core::{Result, env};
use rt_fs::stream::{Readable, Writable};
use serde::{Deserialize, Serialize};
use std::cell::{Cell, RefCell};
use std::io::Write;
use std::time::Instant;

pub use rt_core::Env;

/// `{ ...process.env }`: a snapshot, in order. Change this process's own view with `rt::env::{set, delete}`.
pub fn env() -> Env {
    env::all()
}
/// `process.env[name]`.
pub fn env_var(name: &str) -> Option<String> {
    env::get(name)
}
/// `process.pid`.
pub fn pid() -> i64 {
    std::process::id() as i64
}
/// `process.ppid`.
pub fn ppid() -> i64 {
    unsafe { libc::getppid() as i64 }
}
/// `process.getuid()`.
pub fn getuid() -> i64 {
    unsafe { libc::getuid() as i64 }
}
/// `process.geteuid()`.
pub fn geteuid() -> i64 {
    unsafe { libc::geteuid() as i64 }
}
/// `process.getgid()`.
pub fn getgid() -> i64 {
    unsafe { libc::getgid() as i64 }
}
/// `process.getegid()`.
pub fn getegid() -> i64 {
    unsafe { libc::getegid() as i64 }
}
/// `process.platform`: `linux` or `darwin`.
pub fn platform() -> &'static str {
    match std::env::consts::OS {
        "macos" => "darwin",
        "windows" => "win32",
        os => os,
    }
}
/// `process.arch`: `x64`, `arm64`, `arm`, `ia32`.
pub fn arch() -> &'static str {
    match std::env::consts::ARCH {
        "x86_64" => "x64",
        "aarch64" => "arm64",
        "x86" => "ia32",
        a => a,
    }
}
/// `process.argv.slice(1)`: the arguments after the program.
pub fn args() -> Vec<String> {
    std::env::args_os().skip(1).map(|a| a.to_string_lossy().into_owned()).collect()
}
/// `process.cwd()`. Fails with `ENOENT` when the directory is gone.
pub fn cwd() -> Result<String> {
    std::env::current_dir().map(|p| p.to_string_lossy().into_owned()).map_err(|e| {
        let errno = e.raw_os_error().unwrap_or(libc::EIO);
        let code = rt_core::error::errno_code(errno).unwrap_or("UNKNOWN");
        let gone = if errno == libc::ENOENT { ", the current working directory was likely removed without changing the working directory" } else { "" };
        errno_exception(errno, "uv_cwd").with_message(format!("{code}: process.cwd failed with error {}{gone}, uv_cwd", rt_core::error::uv_message(code)))
    })
}
/// The path of THIS binary. To run a JavaScript file use [`node_path`]: TS's `process.execPath` was node.
/// Settled at the first call, as `process.execPath` is at the start: an update replaces the file under a running daemon.
pub fn exec_path() -> String {
    static PATH: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    let read = || {
        let path = std::env::current_exe();
        // macOS tells it as it was started, through any link.
        #[cfg(target_os = "macos")]
        let path = path.map(|p| std::fs::canonicalize(&p).unwrap_or(p));
        let path = path.map(|p| p.to_string_lossy().into_owned()).unwrap_or_default();
        // What Linux says of a binary whose file is gone.
        match path.strip_suffix(" (deleted)") {
            Some(own) if !std::path::Path::new(&path).exists() => own.to_string(),
            _ => path,
        }
    };
    PATH.get_or_init(read).clone()
}
/// The `node` that runs the JavaScript assets: `ORQUESTER_NODE`, else the one shipped beside this binary
/// (the desktop app), else the first executable `node` on `PATH` (symlinks resolved, as `process.execPath` is),
/// else the usual install places, else `"node"`.
pub fn node_path() -> String {
    if let Some(p) = env::truthy("ORQUESTER_NODE") {
        return p;
    }
    let own = exec_path();
    let own = std::path::Path::new(&own).parent().and_then(|dir| dir.to_str()).unwrap_or_default();
    let path = env::get("PATH").unwrap_or_default();
    let found = std::iter::once(own).chain(path.split(':')).filter(|d| !d.is_empty()).chain(["/usr/local/bin", "/usr/bin", "/opt/homebrew/bin"]).find_map(|dir| {
        let file = std::path::Path::new(dir).join("node");
        let ok = file.is_file() && nix::unistd::access(&file, nix::unistd::AccessFlags::X_OK).is_ok();
        ok.then(|| std::fs::canonicalize(&file).unwrap_or(file))
    });
    found.map_or_else(|| "node".into(), |p| p.to_string_lossy().into_owned())
}
/// `process.version` of the TS daemon: what [`node_path`] answers to `--version` (`v24.1.0`), asked once; `""` without a node.
pub fn node_version() -> String {
    thread_local!(static ASKED: RefCell<Option<(String, String)>> = const { RefCell::new(None) });
    let node = node_path();
    if let Some((_, version)) = ASKED.with_borrow(Clone::clone).filter(|(n, _)| *n == node) {
        return version;
    }
    let out = super::sync::spawn_sync(&node, &["--version"], super::options::SpawnSyncOptions { timeout: 10_000, ..Default::default() });
    let version = out.map(|r| r.stdout_text().trim().to_string()).unwrap_or_default();
    ASKED.set(Some((node, version.clone())));
    version
}
/// `process.umask(mask)`: sets it, returning the previous one. Process-wide: keep it for a synchronous stretch only.
pub fn umask(mask: u32) -> u32 {
    unsafe { libc::umask(mask as libc::mode_t) as u32 }
}

/// What macOS knows of this process.
#[cfg(target_os = "macos")]
fn task() -> Option<libc::proc_taskallinfo> {
    let size = size_of::<libc::proc_taskallinfo>() as i32;
    // SAFETY: plain data, which the kernel fills up to the size given.
    unsafe {
        let mut info: libc::proc_taskallinfo = std::mem::zeroed();
        (libc::proc_pidinfo(libc::getpid(), libc::PROC_PIDTASKALLINFO, 0, (&raw mut info).cast(), size) == size).then_some(info)
    }
}
/// Seconds since this process started.
#[cfg(target_os = "macos")]
fn age() -> Option<f64> {
    let info = task()?.pbsd;
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).ok()?.as_secs_f64();
    Some(now - info.pbi_start_tvsec as f64 - info.pbi_start_tvusec as f64 / 1e6)
}
#[cfg(not(target_os = "macos"))]
fn age() -> Option<f64> {
    let s = std::fs::read_to_string("/proc/self/stat").ok()?;
    let ticks: f64 = s.rsplit_once(')')?.1.split_whitespace().nth(19)?.parse().ok()?;
    let up: f64 = std::fs::read_to_string("/proc/uptime").ok()?.split_whitespace().next()?.parse().ok()?;
    Some(up - ticks / unsafe { libc::sysconf(libc::_SC_CLK_TCK) } as f64)
}
fn started() -> Instant {
    static START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    *START.get_or_init(|| {
        // Since the process started, not since the first call.
        let now = Instant::now();
        now.checked_sub(std::time::Duration::from_secs_f64(age().unwrap_or(0.0).max(0.0))).unwrap_or(now)
    })
}
/// `process.uptime()`, in seconds.
pub fn uptime() -> f64 {
    started().elapsed().as_secs_f64()
}

/// `process.memoryUsage()`. There is no V8 heap: the heap fields report the resident set.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MemoryUsage {
    pub rss: i64,
    pub heap_total: i64,
    pub heap_used: i64,
    pub external: i64,
    pub array_buffers: i64,
}
/// `process.memoryUsage()`.
pub fn memory_usage() -> MemoryUsage {
    #[cfg(target_os = "macos")]
    let resident = task().map(|t| t.ptinfo.pti_resident_size as i64);
    #[cfg(not(target_os = "macos"))]
    let resident = std::fs::read_to_string("/proc/self/statm")
        .ok()
        .and_then(|s| s.split_whitespace().nth(1)?.parse::<i64>().ok())
        .map(|pages| pages * unsafe { libc::sysconf(libc::_SC_PAGESIZE) } as i64);
    // Without it the peak is the closest the platform gives cheaply.
    let rss = resident.unwrap_or_else(|| resource_usage().max_rss * 1024);
    MemoryUsage { rss, heap_total: rss, heap_used: rss, external: 0, array_buffers: 0 }
}

/// `process.resourceUsage()`: times in microseconds, `max_rss` in KiB.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResourceUsage {
    #[serde(rename = "userCPUTime")]
    pub user_cpu_time: i64,
    #[serde(rename = "systemCPUTime")]
    pub system_cpu_time: i64,
    #[serde(rename = "maxRSS")]
    pub max_rss: i64,
    pub shared_memory_size: i64,
    pub unshared_data_size: i64,
    pub unshared_stack_size: i64,
    pub minor_page_fault: i64,
    pub major_page_fault: i64,
    pub swapped_out: i64,
    pub fs_read: i64,
    pub fs_write: i64,
    pub ipc_sent: i64,
    pub ipc_received: i64,
    pub signals_count: i64,
    pub voluntary_context_switches: i64,
    pub involuntary_context_switches: i64,
}
/// `process.resourceUsage()`.
pub fn resource_usage() -> ResourceUsage {
    let mut u: libc::rusage = unsafe { std::mem::zeroed() };
    unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut u) };
    // The fields are narrower on macOS.
    #[allow(clippy::unnecessary_cast)]
    let us = |t: libc::timeval| t.tv_sec as i64 * 1_000_000 + t.tv_usec as i64;
    ResourceUsage {
        user_cpu_time: us(u.ru_utime),
        system_cpu_time: us(u.ru_stime),
        // macOS counts bytes.
        max_rss: if cfg!(target_os = "macos") { u.ru_maxrss as i64 / 1024 } else { u.ru_maxrss as i64 },
        shared_memory_size: u.ru_ixrss as i64,
        unshared_data_size: u.ru_idrss as i64,
        unshared_stack_size: u.ru_isrss as i64,
        minor_page_fault: u.ru_minflt as i64,
        major_page_fault: u.ru_majflt as i64,
        swapped_out: u.ru_nswap as i64,
        fs_read: u.ru_inblock as i64,
        fs_write: u.ru_oublock as i64,
        ipc_sent: u.ru_msgsnd as i64,
        ipc_received: u.ru_msgrcv as i64,
        signals_count: u.ru_nsignals as i64,
        voluntary_context_switches: u.ru_nvcsw as i64,
        involuntary_context_switches: u.ru_nivcsw as i64,
    }
}

/// `process.cpuUsage()`, in microseconds.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct CpuUsage {
    pub user: i64,
    pub system: i64,
}
/// `process.cpuUsage(previous?)`: the total, or what was used since `previous`.
pub fn cpu_usage(previous: Option<CpuUsage>) -> CpuUsage {
    let u = resource_usage();
    let p = previous.unwrap_or_default();
    CpuUsage { user: u.user_cpu_time - p.user, system: u.system_cpu_time - p.system }
}

thread_local! {
    static EXIT: Emitter<i64> = Emitter::new();
    static EXIT_CODE: Cell<Option<i64>> = const { Cell::new(None) };
    static WARNING: Emitter<rt_core::Error> = Emitter::new();
    static TITLE: RefCell<String> = RefCell::new("orquester-daemon".into());
}
/// `process.on("exit", f)`: `f(code)` runs, synchronously, inside [`exit`] on this thread.
pub fn on_exit(f: impl Fn(i64) + 'static) -> Subscription {
    EXIT.with(|e| e.on(move |c| f(*c)))
}
/// `process.exit(code)`: runs the `exit` listeners, then ends the process. The binary's `main` ends with it.
pub fn exit(code: i64) -> ! {
    let exit = EXIT.with(Clone::clone);
    exit.emit(&code);
    let _ = std::io::stdout().flush();
    std::process::exit(code as i32)
}
/// `process.exitCode = code`.
pub fn set_exit_code(code: i64) {
    EXIT_CODE.set(Some(code));
}
/// `process.exitCode`: what `main` passes to [`exit`] when the event loop is done.
pub fn exit_code() -> Option<i64> {
    EXIT_CODE.get()
}
/// `process.on("warning", f)`.
pub fn on_warning(f: impl Fn(&rt_core::Error) + 'static) -> Subscription {
    WARNING.with(|w| w.on(f))
}
/// `process.emitWarning(message, name)`: prints `(node:PID) Name: message` on stderr, then calls the listeners.
pub fn emit_warning(message: &str, name: &'static str) {
    stderr_write(format!("(node:{}) {name}: {message}\n", pid()));
    let warning = WARNING.with(Clone::clone);
    warning.emit(&rt_core::Error::named(name, message));
}
/// `process.emitWarning(message, name, code)`: prints `(node:PID) [CODE] Name: message`; the listeners' error has the code.
pub fn emit_warning_with_code(message: &str, name: &'static str, code: &str) {
    stderr_write(format!("(node:{}) [{code}] {name}: {message}\n", pid()));
    let warning = WARNING.with(Clone::clone);
    warning.emit(&rt_core::Error::named(name, message).with_code(code));
}
/// `process.title`.
pub fn title() -> String {
    TITLE.with_borrow(Clone::clone)
}
/// `process.title = title`: the thread name `ps`/`top` show (15 bytes on Linux).
pub fn set_title(title: &str) {
    TITLE.with_borrow_mut(|t| *t = title.into());
    #[cfg(target_os = "linux")]
    if let Ok(name) = std::ffi::CString::new(title.replace('\0', "")) {
        unsafe { libc::prctl(libc::PR_SET_NAME, name.as_ptr()) };
    }
}
/// `process.stdin`, as a stream: one per process.
pub fn stdin() -> Readable {
    thread_local!(static STDIN: std::cell::OnceCell<Readable> = const { std::cell::OnceCell::new() });
    STDIN.with(|s| s.get_or_init(|| Readable::from_async_read(tokio::io::stdin())).clone())
}
/// `process.stdout`, as a stream to pipe into; for one text use [`stdout_write`].
pub fn stdout() -> Writable {
    thread_local!(static STDOUT: std::cell::OnceCell<Writable> = const { std::cell::OnceCell::new() });
    STDOUT.with(|s| s.get_or_init(|| Writable::from_async_write(tokio::io::stdout())).clone())
}
/// `process.stdout.write(data)`; a closed stdout is ignored.
pub fn stdout_write(data: impl AsRef<[u8]>) {
    let mut out = std::io::stdout().lock();
    let _ = out.write_all(data.as_ref()).and_then(|_| out.flush());
}
/// `process.stderr.write(data)`; a closed stderr is ignored.
pub fn stderr_write(data: impl AsRef<[u8]>) {
    let _ = std::io::stderr().lock().write_all(data.as_ref());
}
