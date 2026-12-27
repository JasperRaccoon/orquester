//! Port of apps/daemon/src/storage/gdu.ts
//!
//! The pinned gdu binary (deploy/install-gdu.sh) and one export run of it.
//!
//! A run is `setpriv --pdeathsig KILL -- nice -n 19 ionice -c 3 gdu -n -x -p -o <file> <dir>` in its own process group: idle I/O class and
//! lowest CPU priority so chats and terminals stay responsive, at most half the cores. The parent-death signal (kept across the
//! nice/ionice execs) kills gdu when the daemon dies, however it dies; the pidfile lets the next start kill one that outlived it anyway
//! (no setpriv on the host). gdu prints no progress while it exports. Its config file is pinned to /dev/null so a `~/.gdu.yaml` in the
//! service user's home cannot change what is scanned. `-i` replaces gdu's default ignore list, so the kernel trees are always passed with
//! the rest.
use indexmap::IndexSet;
use orq_config_3::config_pkg::app_bin_dir;
use orq_desktops_1::desktops::host_status::resolve_tool;
use rt::abort::AbortSignal;
use rt::fs::{self, RmOptions, WriteFileOptions, constants};
use rt::json::Value;
use rt::process::{self, ExecFileOptions, SIGKILL, SIGTERM, Signal, SpawnOptions, SpawnSyncOptions, Stdio};
use rt::time::Timer;
use rt::{Deferred, Env, Error, ErrorClass, Promise, Result, json, str16};
use serde::Serialize;
use std::borrow::Cow;
use std::cell::RefCell;
use std::rc::Rc;

/// install-gdu.sh's link, found even where /usr/local/bin is not on the sessions' PATH.
const DEPLOY_LINK: &str = "/usr/local/bin/gdu";
/// Where nice / ionice live; the daemon's own PATH under systemd may be narrow.
const SYSTEM_PATH: &str = "/usr/local/bin:/usr/bin:/bin";
const VERSION_TIMEOUT_MS: i64 = 10_000;
/// Between SIGTERM and SIGKILL on cancel.
const KILL_GRACE_MS: i64 = 3_000;
const STDERR_TAIL: i64 = 2_000;

/// gdu's default `-i` list, which any explicit `-i` replaces.
pub const KERNEL_TREES: [&str; 4] = ["/proc", "/dev", "/sys", "/run"];

fn executable(path: &str) -> bool {
    fs::sync::access(path, constants::X_OK).and_then(|()| fs::sync::stat(path)).is_ok_and(|stats| stats.is_file())
}

fn tool_env() -> Env {
    Env::from([("PATH".to_owned(), SYSTEM_PATH.to_owned()), ("LC_ALL".to_owned(), "C".to_owned())])
}

/// `<appdir>/bin/gdu`, then the sessions' PATH (`path`, default tmux's `session_path()`), then `/usr/local/bin/gdu`: as voxl is found.
pub fn resolve_gdu_binary(base_dir: &str, path: Option<&str>) -> Option<String> {
    let in_appdir = rt::path::join(&[&app_bin_dir(base_dir), "gdu"]);
    if executable(&in_appdir) {
        return Some(in_appdir);
    }
    if let Some(on_path) = resolve_tool("gdu", path).filter(|found| executable(found)) {
        return Some(on_path);
    }
    executable(DEPLOY_LINK).then(|| DEPLOY_LINK.to_owned())
}

/// `Version:\t v5.39.0` → `v5.39.0`; `None` for anything else.
pub fn parse_gdu_version(stdout: &str) -> Option<String> {
    rt::re!(r"^Version:\s*(\S+)\s*$", "m").exec(stdout).map(|found| found.str(1).to_owned())
}

async fn gdu_version_of(bin: &str) -> Option<String> {
    let options = ExecFileOptions { timeout: VERSION_TIMEOUT_MS, max_buffer: Some(64 * 1024), env: Some(tool_env()), ..ExecFileOptions::default() };
    process::exec_file(bin, &["--version"], options).await.ok().and_then(|output| parse_gdu_version(&output.stdout))
}

/// An installed gdu.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GduScanner {
    pub path: String,
    /// `None` when `--version` did not answer (the scanner then counts as not installed).
    pub version: Option<String>,
}

/// [`GduProbe::new`]'s options.
#[derive(Clone, Default)]
pub struct GduProbeOptions {
    pub base_dir: String,
    /// The PATH to look on, asked on every call; the sessions' one when `None`.
    pub path: Option<Rc<dyn Fn() -> String>>,
}

/// The last `--version` asked: `key` is the path and its mtime.
struct CachedVersion {
    key: String,
    version: Promise<Option<String>>,
}

/// Resolved on every call (installing gdu lights the view up without a restart); `--version` once per path + mtime.
pub struct GduProbe {
    options: GduProbeOptions,
    /// Shared with the task that forgets a `--version` that failed; compared by `Rc::ptr_eq`.
    cached: Rc<RefCell<Option<Rc<CachedVersion>>>>,
}
impl GduProbe {
    /// Nothing asked yet.
    pub fn new(options: GduProbeOptions) -> Self {
        Self { options, cached: Rc::default() }
    }

    /// The gdu on this host now, or `None`. A `--version` that failed (a timeout, a spawn error) is asked again next time.
    pub async fn locate(&self) -> Option<GduScanner> {
        let path = self.options.path.as_ref().map(|path| path());
        let path = resolve_gdu_binary(&self.options.base_dir, path.as_deref())?;
        // Raced with a removal: --version fails and says so.
        let mtime = fs::sync::stat(&path).map_or(0.0, |stats| stats.mtime_ms());
        let key = format!("{path}\0{}", rt::num::to_string(mtime));
        let current = self.cached.borrow().as_ref().filter(|cached| cached.key == key).map(|cached| cached.version.clone());
        let version = match current {
            Some(version) => version,
            None => self.ask(key, path.clone()),
        };
        Some(GduScanner { path, version: version.await })
    }

    /// Runs `path --version` as the cached one.
    fn ask(&self, key: String, path: String) -> Promise<Option<String>> {
        let asked = Deferred::new();
        let entry = Rc::new(CachedVersion { key, version: asked.promise() });
        self.cached.replace(Some(entry.clone()));
        let cached = self.cached.clone();
        let answer = asked.promise();
        rt::spawn(async move {
            let version = gdu_version_of(&path).await;
            // A --version that failed (a timeout, a spawn error) is asked again next time: forgotten before anyone hears of it.
            if version.is_none() {
                let mut cached = cached.borrow_mut();
                if cached.as_ref().is_some_and(|current| Rc::ptr_eq(current, &entry)) {
                    *cached = None;
                }
            }
            asked.resolve(version);
        })
        .detach();
        answer
    }
}

/// pflag reads each `-i` value as CSV: quote a path that a comma or quote would split.
fn csv_field(value: &str) -> Cow<'_, str> {
    if value.contains(['"', ',', '\n', '\r']) { format!("\"{}\"", value.replace('"', "\"\"")).into() } else { value.into() }
}

/// One export run ([`run_gdu_export`]).
#[derive(Clone, Debug, Default)]
pub struct GduExportRun {
    pub bin: String,
    /// Directory to scan (a volume's mount point).
    pub root: String,
    /// Absolute directories to skip, on top of [`KERNEL_TREES`].
    pub ignore: Vec<String>,
    pub out_file: String,
    /// Working directory for gdu (must exist).
    pub cwd: String,
    pub signal: Option<AbortSignal>,
    /// Defaults to half the cores.
    pub cores: Option<i64>,
    /// Written while gdu runs (see [`kill_leftover_scan`]), removed when it exits.
    pub pid_file: Option<String>,
}

/// What [`gdu_export_command`] answers.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GduExportCommand {
    pub command: String,
    pub args: Vec<String>,
}

thread_local!(static SETPRIV_PROBE: RefCell<Option<Option<String>>> = const { RefCell::new(None) });

/// setpriv when it supports `--pdeathsig` (util-linux ≥ 2.33; older ones would make every scan fail to start), else `None`. Probed once
/// per daemon: `setpriv --help` lists the option.
fn setpriv_with_pdeathsig() -> Option<String> {
    if let Some(probed) = SETPRIV_PROBE.with_borrow(Clone::clone) {
        return probed;
    }
    let supported = resolve_tool("setpriv", Some(SYSTEM_PATH)).filter(|path| {
        let options = SpawnSyncOptions { timeout: VERSION_TIMEOUT_MS, env: Some(tool_env()), ..SpawnSyncOptions::default() };
        process::exec_file_sync(path, &["--help"], options).is_ok_and(|help| help.contains("--pdeathsig"))
    });
    SETPRIV_PROBE.set(Some(supported.clone()));
    supported
}

/// The command line for a run.
pub fn gdu_export_command(run: &GduExportRun) -> GduExportCommand {
    let ignore: IndexSet<&str> = KERNEL_TREES.into_iter().chain(run.ignore.iter().map(String::as_str)).collect();
    let ignore: Vec<Cow<'_, str>> = ignore.into_iter().map(csv_field).collect();
    let cores = run.cores.unwrap_or_else(|| (rt::os::available_parallelism() / 2).max(1));
    let mut line: Vec<String> = Vec::new();
    let mut add = |parts: &[&str]| line.extend(parts.iter().map(|part| (*part).to_owned()));
    if let Some(setpriv) = setpriv_with_pdeathsig() {
        add(&[&setpriv, "--pdeathsig", "KILL", "--"]);
    }
    if let Some(nice) = resolve_tool("nice", Some(SYSTEM_PATH)) {
        add(&[&nice, "-n", "19"]);
    }
    if let Some(ionice) = resolve_tool("ionice", Some(SYSTEM_PATH)) {
        add(&[&ionice, "-c", "3"]);
    }
    add(&[&run.bin, "--config-file", "/dev/null", "-n", "-p", "-x", "-m", &cores.to_string()]);
    add(&["--output-attrs", "name,asize,dsize,ino", "-i", &ignore.join(","), "-o", &run.out_file, &run.root]);
    let command = line.remove(0);
    GduExportCommand { command, args: line }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ScanPidRecord {
    pgid: i64,
    /// Field 22 of /proc/<pid>/stat: with the boot id, tells a reused pid apart.
    start_time: String,
    boot_id: String,
}

struct ProcessIdentity {
    pgid: i64,
    start_time: String,
}

/// Process group and start time of `pid`, from /proc; `None` when it is gone.
fn process_identity(pid: i64) -> Option<ProcessIdentity> {
    let stat = fs::sync::read_file_to_string(&format!("/proc/{pid}/stat")).ok()?;
    // The command name (field 2) is parenthesised and may hold spaces; fields 3… follow the last ")".
    let fields: Vec<&str> = stat.get(stat.rfind(')')? + 2..)?.split(' ').collect();
    let pgid = fields.get(2)?.parse().ok()?;
    let start_time = fields.get(19).filter(|field| !field.is_empty())?;
    Some(ProcessIdentity { pgid, start_time: (*start_time).to_owned() })
}

fn boot_id() -> String {
    fs::sync::read_file_to_string("/proc/sys/kernel/random/boot_id").map_or_else(|_| String::new(), |id| str16::trim(&id).to_owned())
}

fn write_pid_file(file: &str, pid: i64) {
    let Some(identity) = process_identity(pid) else { return };
    let record = ScanPidRecord { pgid: pid, start_time: identity.start_time, boot_id: boot_id() };
    // A full disk: the parent-death signal still covers a daemon crash.
    let _ = fs::sync::write_file_with(file, json::stringify(&record), WriteFileOptions::new().mode(0o600));
}

/// Kill the gdu process group a previous daemon recorded in `pid_file` if it is still that same process (same boot, start time and group),
/// then remove the file. Run before a stale export is cleaned up or a new scan can start. Answers whether it killed one.
pub async fn kill_leftover_scan(pid_file: &str) -> bool {
    let Ok(text) = fs::read_file_to_string(pid_file).await else { return false };
    let mut killed = false;
    // A torn file or a group already gone is no error.
    if let Ok(record) = json::parse(&text) {
        let same_boot = record.get("bootId").and_then(Value::as_str).is_some_and(|boot| boot == boot_id());
        if let Some(pgid) = record.get("pgid").and_then(json::int).filter(|pgid| *pgid > 1 && same_boot)
            && let Some(identity) = process_identity(pgid)
            && identity.pgid == pgid
            && record.get("startTime").and_then(Value::as_str) == Some(identity.start_time.as_str())
        {
            killed = process::kill(-pgid, SIGKILL).is_ok();
        }
    }
    let _ = fs::rm(pid_file, RmOptions::FORCE).await;
    killed
}

/// The scan was aborted.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ScanCancelledError;
impl ErrorClass for ScanCancelledError {
    fn name(&self) -> Cow<'static, str> {
        "ScanCancelledError".into()
    }
    fn message(&self) -> String {
        "The scan was cancelled.".to_owned()
    }
}

/// Run gdu to export `run.root` into `run.out_file`. Resolves when gdu exited 0; fails with gdu's last stderr line otherwise, or with
/// [`ScanCancelledError`] when `signal` aborted (the whole process group is killed: TERM, then KILL). gdu starts at the first poll:
/// `rt::spawn` it to go on meanwhile.
pub async fn run_gdu_export(run: GduExportRun) -> Result<()> {
    if run.signal.as_ref().is_some_and(AbortSignal::aborted) {
        return Err(ScanCancelledError.into());
    }
    let GduExportCommand { command, args } = gdu_export_command(&run);
    let mut env = tool_env();
    // GOGC=25: gdu holds the whole tree in memory; on a 12.5M-entry disk this takes its peak RSS from 7.4 to 5.4 GiB at the same scan
    // time.
    env.extend([("HOME".to_owned(), run.cwd.clone()), ("GOGC".to_owned(), "25".to_owned())]);
    let options = SpawnOptions {
        cwd: Some(run.cwd.clone()),
        detached: true,
        stdio: [Stdio::Ignore, Stdio::Pipe, Stdio::Pipe].into(),
        env: Some(env),
        ..SpawnOptions::default()
    };
    let child = process::spawn(&command, &args, options)?;
    // spawn() returns once the child has called setsid() and exec'd: its pid is its group.
    if let (Some(pid_file), Some(pid)) = (&run.pid_file, child.pid) {
        write_pid_file(pid_file, pid);
    }
    let pid_file = run.pid_file.clone();
    let remove_pid_file = move || {
        if let Some(pid_file) = &pid_file {
            // One that stays is left for the next start, which checks it is still this process.
            let _ = fs::sync::rm(pid_file, RmOptions::FORCE);
        }
    };
    let stderr: Rc<RefCell<String>> = Rc::default();
    child.stdout().resume();
    let kept = stderr.clone();
    child.stderr().set_encoding_utf8().on_text(move |text| {
        let mut stderr = kept.borrow_mut();
        stderr.push_str(text);
        *stderr = str16::slice_from(&stderr, -STDERR_TAIL).into_owned();
    });
    let kill_timer: Rc<RefCell<Option<Timer>>> = Rc::default();
    let gdu = child.clone();
    let signal_group = Rc::new(move |signal: Signal| {
        if let Some(pid) = gdu.pid.filter(|_| gdu.exit_code().is_none() && gdu.signal_code().is_none()) {
            // It may be gone already.
            let _ = process::kill(-pid, signal);
        }
    });
    let timer = kill_timer.clone();
    let aborting = run.signal.clone().map(|signal| {
        let id = signal.on_abort(move |_| {
            signal_group(SIGTERM);
            let signal_group = signal_group.clone();
            timer.replace(Some(rt::time::set_timeout(KILL_GRACE_MS, move || signal_group(SIGKILL)).unref()));
        });
        (signal, id)
    });
    let stop_listening = move || {
        if let Some((signal, id)) = &aborting {
            signal.off(*id);
        }
    };
    let ended = Deferred::<Result<()>>::new();
    let (settle, stop, remove) = (ended.clone(), stop_listening.clone(), remove_pid_file.clone());
    child.once_error(move |error| {
        stop();
        remove();
        settle.reject(Error::new(format!("gdu could not start: {}", error.message())));
    });
    let settle = ended.clone();
    child.once_close(move |code, signal| {
        stop_listening();
        remove_pid_file();
        if let Some(timer) = kill_timer.take() {
            timer.clear();
        }
        if run.signal.as_ref().is_some_and(AbortSignal::aborted) {
            settle.reject(ScanCancelledError.into());
        } else if code == Some(0) {
            settle.resolve(Ok(()));
        } else {
            let how = match signal {
                Some(signal) => format!("was killed by {signal}"),
                None => format!("exited with code {}", code.map_or_else(|| "null".to_owned(), |code| code.to_string())),
            };
            let stderr = stderr.borrow();
            let detail = str16::trim(str16::trim(&stderr).rsplit('\n').next().unwrap_or_default());
            let detail = if detail.is_empty() { String::new() } else { format!(": {detail}") };
            settle.reject(Error::new(format!("gdu {how}{detail}")));
        }
    });
    ended.promise().await
}

#[cfg(test)]
#[path = "gdu_test.rs"]
mod gdu_test;
