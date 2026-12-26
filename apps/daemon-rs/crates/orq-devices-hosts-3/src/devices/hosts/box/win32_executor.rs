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
use super::android_executor::{BoxLinkFn, box_executor, listening, or, pick_hub_port, require_connected, run_box_process};
use super::win32_remote::{
    NoDesktopSessionError, WIN_DETACH_SCRIPT, WIN_DOWNLOAD_SCRIPT, WIN_MEMORY_SCRIPT, WIN_PROCESSES_SCRIPT, WIN_TCP_SCRIPT, WindowsSession, from_windows_path,
    parse_power_shell_json, powershell_command, to_windows_path, windows_command_line, windows_launch_session,
};
use async_trait::async_trait;
use orq_api_5::api_pkg::{BoxAgentCapability, BoxExecSession};
use orq_boxes_1::boxes::contracts::BoxExecOptions;
use orq_devices_1::devices::android::env::{android_layout_at, appdir_marker};
use orq_devices_1::devices::android::exec::{ExecFn, ExecOptions, ExecResult};
use orq_devices_1::devices::android::executor::{DetachedSpawn, DeviceExecutor};
use orq_devices_1::devices::android::procs::{ProcSource, ProcStat, TcpRow};
use orq_devices_1::devices::toolchain::download::DownloadFn;
use rt::abort::AbortSignal;
use rt::json::{Map, Value};
use rt::path::{basename, extname};
use rt::process::Signal;
use rt::time::now_ms;
use rt::{Env, Error, str16};
use std::cell::RefCell;
use std::collections::HashMap;
use std::ops::{Deref, DerefMut};
use std::rc::Rc;

/// A read (process list, sockets, memory): PowerShell starts in about a second on a small machine.
const READ_MS: i64 = 60_000;
/// Process reads this close together share one query (a boot wait reads stat, then ownership).
pub const PROCESS_CACHE_MS: i64 = 750;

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
    let WindowsRunOptions { mut exec, session } = options;
    let spec = BoxExecOptions {
        command: to_windows_path(command),
        args: args.iter().map(|arg| to_windows_path(arg)).collect(),
        env: exec.env.take().map(|env| env.into_iter().map(|(key, value)| (key, to_windows_path(&value))).collect()),
        cwd: exec.cwd.take().filter(|cwd| !cwd.is_empty()).map(|cwd| to_windows_path(&cwd)),
        session: (session == Some(WindowsSession::Desktop)).then_some(BoxExecSession::Desktop),
        ..Default::default()
    };
    let ended = run_box_process(link, spec, exec).await;
    let number = match ended.exit.signal.as_deref() {
        None | Some("") => -1,
        Some("SIGKILL") => 128 + 9,
        Some(_) => 128 + 15,
    };
    let exit_code = ended.exit.code.unwrap_or(number);
    WindowsRunResult {
        result: ExecResult { exit_code, stdout: ended.stdout, stderr: ended.stderr, timed_out: ended.timed_out },
        error_code: ended.error_code.filter(|code| !code.is_empty()),
    }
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
    let run = powershell_command(script);
    let exec = ExecOptions { env: options.env, signal: options.signal, timeout_ms: Some(options.timeout_ms.unwrap_or(READ_MS)), ..Default::default() };
    let result = run_on_windows(link, &run.command, &run.args, WindowsRunOptions { exec, session: options.session }).await;
    let stderr = str16::trim(&result.stderr);
    if result.error_code.as_deref() == Some("NO_DESKTOP_SESSION") {
        return Err(if result.stderr.is_empty() { NoDesktopSessionError::default() } else { NoDesktopSessionError::new(result.stderr.clone()) }.into());
    }
    if let Some(value) = parse_power_shell_json(&result.stdout) {
        return Ok(value);
    }
    let why = if result.timed_out {
        "it timed out".to_owned()
    } else if result.exit_code == -1 {
        or(stderr, "the box did not answer").to_owned()
    } else {
        let last = rt::re!(r"\r?\n").split(stderr).into_iter().rfind(|line| !line.starts_with("#< CLIXML"));
        or(last.unwrap_or_default(), &format!("exit {}", result.exit_code)).to_owned()
    };
    Err(Error::new(format!("PowerShell on the box failed: {why}")))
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

fn process_row(value: &Value) -> Option<WindowsProcessRow> {
    let row = value.as_array().filter(|row| row.len() >= 6)?;
    let number = |at: usize| row.get(at).and_then(Value::as_f64).unwrap_or(0.0);
    let text = |at: usize| row.get(at).and_then(Value::as_str).filter(|text| !text.is_empty()).map(str::to_owned);
    Some(WindowsProcessRow {
        pid: row[0].as_i64().filter(|pid| *pid > 0)?,
        ppid: number(1) as i64,
        name: row[2].as_str()?.to_owned(),
        started_ms: number(3),
        cpu100ns: number(4),
        path: text(5),
        command_line: text(6),
    })
}

/// A process row as the shared modules read `/proc/<pid>/stat`.
pub fn proc_stat_of_row(row: &WindowsProcessRow) -> ProcStat {
    ProcStat {
        pid: row.pid,
        comm: rt::re!(r"\.exe$", "i").replace(&row.name, ""),
        state: "R".to_owned(),
        ppid: row.ppid,
        pgrp: row.pid,
        cpu_ticks: (row.cpu100ns / 100_000.0).floor() as i64,
        start_ticks: (row.started_ms > 0.0).then(|| (row.started_ms / 10.0).floor() as i64),
    }
}

/// `Get-NetTCPConnection` states as `/proc/net/tcp` hex states.
fn tcp_state(state: &str) -> &'static str {
    match state {
        "Listen" => "0A",
        "Established" => "01",
        _ => "00",
    }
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
impl WindowsBoxExecutor {
    /// One process (`pid`), or all of them.
    async fn processes(&self, pid: Option<i64>) -> rt::Result<Vec<WindowsProcessRow>> {
        require_connected(&self.link)?;
        let env = pid.map(|pid| Env::from_iter([("ORQ_PID".to_owned(), pid.to_string())]));
        let value = run_power_shell(&self.link, WIN_PROCESSES_SCRIPT, PowerShellOptions { env, ..Default::default() }).await?;
        Ok(value.get("processes").and_then(Value::as_array).into_iter().flatten().filter_map(process_row).collect())
    }
    async fn process_of(&self, pid: i64) -> rt::Result<Option<Rc<WindowsProcessRow>>> {
        if pid <= 0 {
            return Ok(None);
        }
        let hit = self.cache.borrow().get(&pid).cloned();
        if let Some((at, row)) = hit
            && now_ms() - at < PROCESS_CACHE_MS
        {
            return Ok(row);
        }
        let row = self.processes(Some(pid)).await?.into_iter().find(|entry| entry.pid == pid).map(Rc::new);
        self.cache.borrow_mut().insert(pid, (now_ms(), row.clone()));
        Ok(row)
    }
    /// Whether the process's executable lives under the device root.
    fn owned(row: &WindowsProcessRow, root: &str) -> bool {
        let Some(path) = &row.path else { return false };
        from_windows_path(path).to_lowercase().starts_with(&format!("{}/", root.trim_end_matches('/').to_lowercase()))
    }
    async fn kill(&self, pid: i64) -> rt::Result<bool> {
        require_connected(&self.link)?;
        self.cache.borrow_mut().remove(&pid);
        let args = ["/T", "/F", "/PID", &pid.to_string()].map(str::to_owned);
        let options = ExecOptions { timeout_ms: Some(READ_MS), ..Default::default() };
        let result = run_on_windows(&self.link, "taskkill.exe", &args, options.into()).await;
        if result.exit_code == -1 {
            return Err(Error::new(format!("stopping process {pid} failed: {}", or(str16::trim(&result.stderr), "the box did not answer"))));
        }
        Ok(result.exit_code == 0)
    }
}
#[async_trait(?Send)]
impl ProcSource for WindowsBoxExecutor {
    async fn proc_stat(&self, pid: i64) -> rt::Result<Option<ProcStat>> {
        Ok(self.process_of(pid).await?.map(|row| proc_stat_of_row(&row)))
    }
    async fn environ(&self, pid: i64) -> rt::Result<Option<Env>> {
        let Some(row) = self.process_of(pid).await? else { return Ok(None) };
        let Some(root) = (self.options.root)().filter(|root| !root.is_empty() && Self::owned(&row, root)) else { return Ok(Some(Env::new())) };
        let marker = appdir_marker(&android_layout_at(&root));
        Ok(Some(Env::from_iter([(marker.key, marker.value)])))
    }
    async fn cmdline(&self, pid: i64) -> rt::Result<Vec<String>> {
        let row = self.process_of(pid).await?;
        Ok(row.and_then(|row| row.command_line.as_deref().map(from_windows_path)).into_iter().collect())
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
        let session = windows_launch_session(args);
        if session == WindowsSession::Desktop && !(self.link)()?.capabilities().contains(&BoxAgentCapability::DesktopSession) {
            return Err(NoDesktopSessionError::default().into());
        }
        // Start-Process needs the file itself: `…/emulator/emulator` is `emulator.exe`.
        let exe = if extname(command).is_empty() { format!("{command}.exe") } else { command.to_owned() };
        let args: Vec<String> = args.iter().map(|arg| to_windows_path(arg)).collect();
        let mut env = options.env;
        env.extend([("ORQ_EXE".to_owned(), exe), ("ORQ_ARGS".to_owned(), windows_command_line(&args)), ("ORQ_LOG".to_owned(), options.log_path)]);
        env.extend(options.cwd.filter(|cwd| !cwd.is_empty()).map(|cwd| ("ORQ_CWD".to_owned(), cwd)));
        let value = run_power_shell(&self.link, WIN_DETACH_SCRIPT, PowerShellOptions { env: Some(env), session: Some(session), ..Default::default() }).await?;
        let pid = value.get("pid").and_then(Value::as_i64).filter(|pid| *pid > 0);
        pid.ok_or_else(|| Error::new(format!("{} did not start on the box", basename(command))))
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
        Ok(self.processes(None).await?.iter().map(proc_stat_of_row).collect())
    }
    async fn signal(&self, pgid: Option<i64>, pid: i64, _signal: Signal) -> rt::Result<bool> {
        if let Some(pgid) = pgid
            && pgid > 1
            && self.kill(pgid).await?
        {
            return Ok(true);
        }
        if pid > 1 && Some(pid) != pgid { self.kill(pid).await } else { Ok(false) }
    }
    async fn tcp_rows(&self) -> rt::Result<Vec<TcpRow>> {
        require_connected(&self.link)?;
        let value = run_power_shell(&self.link, WIN_TCP_SCRIPT, PowerShellOptions::default()).await?;
        let row = |entry: &Value| {
            let [local_address, local_port, remote_address, remote_port, state, ..] = entry.as_array()?.as_slice() else { return None };
            Some(TcpRow {
                local_address: rt::json::string(local_address),
                local_port: local_port.as_f64()? as i64,
                remote_address: rt::json::string(remote_address),
                remote_port: remote_port.as_f64().map_or(0, |port| port as i64),
                state: tcp_state(&rt::json::string(state)).to_owned(),
            })
        };
        Ok(value.get("sockets").and_then(Value::as_array).into_iter().flatten().filter_map(row).collect())
    }
    async fn is_port_free(&self, port: i64) -> rt::Result<bool> {
        Ok(!listening(self).await?.contains(&port))
    }
    async fn pick_free_port(&self) -> rt::Result<i64> {
        pick_hub_port(self, "no free port on the box").await
    }
    async fn mem_available(&self) -> rt::Result<Option<i64>> {
        require_connected(&self.link)?;
        let value = run_power_shell(&self.link, WIN_MEMORY_SCRIPT, PowerShellOptions::default()).await?;
        Ok(value.get("freeMemBytes").and_then(Value::as_f64).map(|bytes| bytes as i64))
    }
    fn download(&self) -> DownloadFn {
        let link = self.link.clone();
        Rc::new(move |file, dest, options| {
            let link = link.clone();
            Box::pin(async move {
                let env = [("ORQ_URL", file.url.to_string()), ("ORQ_SHA256", file.sha256.to_string()), ("ORQ_DEST", dest)];
                let run = PowerShellOptions {
                    env: Some(env.map(|(key, value)| (key.to_owned(), value)).into_iter().collect()),
                    timeout_ms: Some(30 * 60_000),
                    signal: Some(options.signal.clone()),
                    session: None,
                };
                let value = run_power_shell(&link, WIN_DOWNLOAD_SCRIPT, run).await?;
                options.signal.throw_if_aborted()?;
                if value.get("ok") != Some(&Value::Bool(true)) {
                    let error = value.get("error").and_then(Value::as_str).unwrap_or("no reason given");
                    return Err(Error::new(format!("Downloading {} on the box failed: {error}", file.url)));
                }
                if let (Some(size), Some(on_progress)) = (file.size.filter(|size| *size != 0), &options.on_progress) {
                    on_progress(size, Some(size));
                }
                Ok(())
            })
        })
    }
}

#[cfg(test)]
#[path = "win32_executor_test.rs"]
mod win32_executor_test;
