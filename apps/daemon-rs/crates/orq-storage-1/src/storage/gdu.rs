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
use rt::abort::AbortSignal;
use rt::{ErrorClass, Promise, Result};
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
const STDERR_TAIL: usize = 2_000;

/// gdu's default `-i` list, which any explicit `-i` replaces.
pub const KERNEL_TREES: [&str; 4] = ["/proc", "/dev", "/sys", "/run"];

/// `<appdir>/bin/gdu`, then the sessions' PATH (`path`, default tmux's `session_path()`), then `/usr/local/bin/gdu`: as voxl is found.
pub fn resolve_gdu_binary(base_dir: &str, path: Option<&str>) -> Option<String> {
    todo!()
}

/// `Version:\t v5.39.0` → `v5.39.0`; `None` for anything else.
pub fn parse_gdu_version(stdout: &str) -> Option<String> {
    todo!()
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
        todo!()
    }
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

/// The command line for a run.
pub fn gdu_export_command(run: &GduExportRun) -> GduExportCommand {
    todo!()
}

/// Kill the gdu process group a previous daemon recorded in `pid_file` if it is still that same process (same boot, start time and group),
/// then remove the file. Run before a stale export is cleaned up or a new scan can start. Answers whether it killed one.
pub async fn kill_leftover_scan(pid_file: &str) -> bool {
    todo!()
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
    todo!()
}
