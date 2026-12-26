//! Port of apps/daemon/src/devices/hosts/box/win32-executor.ts: the [`DeviceExecutor`] of a Windows machine paired for Android
//! emulators. The shared Android modules (emulator launch and stop, golden snapshots, hub, agent-device, AVDs) run there over the box's
//! `BoxConnection`, with what Linux reads from `/proc` and does with `setsid`/`kill` done the Windows way:
//!
//! - **exec:** programs run directly (orq-agent resolves `PATHEXT`, so `adb` is `adb.exe` and `avdmanager` is `avdmanager.bat`);
//!   arguments, `cwd` and environment values that are drive paths get `\` separators ([`to_windows_path`]).
//! - **Detached processes:** `Start-Process` from a PowerShell script ([`WIN_DETACH_SCRIPT`]); the process outlives the exec, orq-agent
//!   and the link (orq-agent lifts its job's kill-on-close once the script exited). A command line with `-gpu host` runs in the
//!   signed-in user's desktop session through orq-agent's desktop-session helper (`session: "desktop"`), only while the box advertises
//!   `desktop-session`; otherwise it fails with [`NoDesktopSessionError`].
//! - **Processes:** CIM `Win32_Process` rows as [`ProcStat`]s: `comm` is the image name without `.exe`, `pgrp` the pid itself (Windows
//!   has no process groups; a launcher's children are found by parent pid), `cpu_ticks` in 1/100 s, `start_ticks` the creation time in
//!   1/100 s. Reads within [`PROCESS_CACHE_MS`] share one query.
//! - **Ownership:** a process's environment cannot be read on Windows, so `environ` answers this host's marker (`ANDROID_AVD_HOME`,
//!   `env.rs` `appdir_marker`) for a process whose executable lives under the device root (Node, the SDK's emulator, adb) and nothing
//!   for any other; `cmdline` is the command line as one entry with `/` separators (how this host's paths are spelled).
//! - **Signals:** `taskkill /T /F` on the process tree (the graceful stop is `adb emu kill`).
//! - **Sockets, memory, downloads:** `Get-NetTCPConnection`, CIM free memory, a pinned download checked with `Get-FileHash` there.
//!
//! Like the Linux box executor, reads fail when the box cannot be reached, so an unreachable box never reads as "the process is gone".
use super::android_executor::{BoxLinkFn, box_executor};
use super::win32_remote::{NoDesktopSessionError, WIN_DETACH_SCRIPT, WindowsSession, to_windows_path};
use async_trait::async_trait;
use orq_devices_1::devices::android::exec::{ExecFn, ExecOptions, ExecResult};
use orq_devices_1::devices::android::executor::{DetachedSpawn, DeviceExecutor};
use orq_devices_1::devices::android::procs::{ProcSource, ProcStat, TcpRow};
use orq_devices_1::devices::toolchain::download::DownloadFn;
use rt::Env;
use rt::abort::AbortSignal;
use rt::json::{Map, Value};
use rt::process::Signal;
use std::cell::RefCell;
use std::collections::HashMap;
use std::ops::{Deref, DerefMut};
use std::rc::Rc;

const OUTPUT_CAP: usize = 1024 * 1024;
const KILL_GRACE_MS: i64 = 5_000;
/// A read (process list, sockets, memory): PowerShell starts in about a second on a small machine.
const READ_MS: i64 = 60_000;
/// Process reads this close together share one query (a boot wait reads stat, then ownership).
pub const PROCESS_CACHE_MS: i64 = 750;
const HUB_PORT_MIN: i64 = 20_000;
const HUB_PORT_SPAN: i64 = 10_000;

/// [`run_on_windows`]'s options: [`ExecOptions`], which it derefs to, and the session.
#[derive(Clone, Default)]
pub struct WindowsRunOptions {
    pub exec: ExecOptions,
    /// Run in the signed-in user's desktop session (the box must advertise `desktop-session`).
    pub session: Option<WindowsSession>,
}
impl Deref for WindowsRunOptions {
    type Target = ExecOptions;
    fn deref(&self) -> &ExecOptions {
        &self.exec
    }
}
impl DerefMut for WindowsRunOptions {
    fn deref_mut(&mut self) -> &mut ExecOptions {
        &mut self.exec
    }
}
impl From<ExecOptions> for WindowsRunOptions {
    fn from(exec: ExecOptions) -> Self {
        Self { exec, session: None }
    }
}

/// [`run_on_windows`]'s answer: an [`ExecResult`], which it derefs to, and the box's refusal code.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WindowsRunResult {
    pub result: ExecResult,
    /// The code the box refused the exec with (`NO_DESKTOP_SESSION`).
    pub error_code: Option<String>,
}
impl Deref for WindowsRunResult {
    type Target = ExecResult;
    fn deref(&self) -> &ExecResult {
        &self.result
    }
}

#[derive(Clone)]
pub struct WindowsExecutorOptions {
    /// The device root (`/` separators), once the probe found it: processes under it are this host's.
    pub root: Rc<dyn Fn() -> Option<String>>,
}

/// A program run to completion on the box; answers like the local runner (`-1`: it did not start). It runs to its end even if the future
/// is dropped.
pub async fn run_on_windows(link: &BoxLinkFn, command: &str, args: &[String], options: WindowsRunOptions) -> WindowsRunResult {
    todo!()
}

/// The options of [`run_power_shell`].
#[derive(Clone, Default)]
pub struct PowerShellOptions {
    /// The script's values (`ORQ_*`).
    pub env: Option<Env>,
    /// 60 s when `None`.
    pub timeout_ms: Option<i64>,
    pub signal: Option<AbortSignal>,
    pub session: Option<WindowsSession>,
}

/// A PowerShell script's JSON line. Fails when it did not run or printed none ([`NoDesktopSessionError`] when the box has no desktop
/// session for it).
pub async fn run_power_shell(link: &BoxLinkFn, script: &str, options: PowerShellOptions) -> rt::Result<Map<String, Value>> {
    todo!()
}

/// One `WIN_PROCESSES_SCRIPT` row.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct WindowsProcessRow {
    pub pid: i64,
    pub ppid: i64,
    pub name: String,
    pub started_ms: f64,
    pub cpu100ns: f64,
    pub path: Option<String>,
    pub command_line: Option<String>,
}

/// A process row as the shared modules read `/proc/<pid>/stat`.
pub fn proc_stat_of_row(row: &WindowsProcessRow) -> ProcStat {
    todo!()
}

/// The executor of the Windows machine behind `link`.
pub fn windows_box_executor(link: BoxLinkFn, options: WindowsExecutorOptions) -> Rc<dyn DeviceExecutor> {
    Rc::new(WindowsBoxExecutor { files: box_executor(link.clone()), link, options, cache: RefCell::default() })
}

struct WindowsBoxExecutor {
    link: BoxLinkFn,
    options: WindowsExecutorOptions,
    /// The file calls.
    files: Rc<dyn DeviceExecutor>,
    /// Pid → when it was read (epoch ms) and its row.
    cache: RefCell<HashMap<i64, (i64, Option<Rc<WindowsProcessRow>>)>>,
}
#[async_trait(?Send)]
impl ProcSource for WindowsBoxExecutor {
    async fn proc_stat(&self, pid: i64) -> rt::Result<Option<ProcStat>> {
        todo!()
    }
    async fn environ(&self, pid: i64) -> rt::Result<Option<Env>> {
        todo!()
    }
    async fn cmdline(&self, pid: i64) -> rt::Result<Vec<String>> {
        todo!()
    }
}
#[async_trait(?Send)]
impl DeviceExecutor for WindowsBoxExecutor {
    fn r#where(&self) -> &str {
        self.files.r#where()
    }
    fn exec(&self) -> ExecFn {
        let link = self.link.clone();
        Rc::new(move |command, args, options| {
            let link = link.clone();
            Box::pin(async move { Ok(run_on_windows(&link, &command, &args, options.into()).await.result) })
        })
    }
    async fn spawn_detached(&self, command: &str, args: &[String], options: DetachedSpawn) -> rt::Result<i64> {
        todo!()
    }
    async fn read_text(&self, path: &str) -> rt::Result<Option<String>> {
        self.files.read_text(path).await
    }
    async fn write_text(&self, path: &str, text: &str, mode: Option<u32>) -> rt::Result<()> {
        self.files.write_text(path, text, mode).await
    }
    async fn exists(&self, path: &str) -> rt::Result<bool> {
        self.files.exists(path).await
    }
    async fn mkdir(&self, path: &str, mode: Option<u32>) -> rt::Result<()> {
        self.files.mkdir(path, mode).await
    }
    async fn remove(&self, path: &str) -> rt::Result<()> {
        self.files.remove(path).await
    }
    async fn rename(&self, from: &str, to: &str) -> rt::Result<()> {
        self.files.rename(from, to).await
    }
    async fn list(&self, path: &str) -> rt::Result<Vec<String>> {
        self.files.list(path).await
    }
    async fn proc_stats(&self) -> rt::Result<Vec<ProcStat>> {
        todo!()
    }
    async fn signal(&self, pgid: Option<i64>, pid: i64, signal: Signal) -> rt::Result<bool> {
        todo!()
    }
    async fn tcp_rows(&self) -> rt::Result<Vec<TcpRow>> {
        todo!()
    }
    async fn is_port_free(&self, port: i64) -> rt::Result<bool> {
        todo!()
    }
    async fn pick_free_port(&self) -> rt::Result<i64> {
        todo!()
    }
    async fn mem_available(&self) -> rt::Result<Option<i64>> {
        todo!()
    }
    fn download(&self) -> DownloadFn {
        todo!()
    }
}
