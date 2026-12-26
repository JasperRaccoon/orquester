//! Port of apps/daemon/src/devices/android/executor.ts: where the Android tooling runs, this machine or a box reached over its
//! `BoxConnection`. The emulator, golden-snapshot, hub, agent-device, SDK and AVD modules take a [`DeviceExecutor`] (absent:
//! [`local_executor`]), so one code path drives the local host and Linux box hosts alike.
//!
//! What it covers: programs run to completion (`exec`, never a shell), detached processes in their own session with output
//! appended to a log file (`spawn_detached`; the pid is the process group), small text files (atomic writes), directory listings,
//! and `/proc` reads for process liveness, CPU time, listening sockets and free memory. Paths are the executor's own (box paths
//! for a box).
use super::exec::{ExecFn, exec_file_fn};
use super::procs::{ProcSource, ProcStat, TcpRow, list_proc_stats, read_cmdline, read_environ, read_mem_available, read_proc_stat};
use crate::devices::toolchain::download::{DownloadFn, download_pinned_fn};
use async_trait::async_trait;
use rt::process::Signal;
use rt::{Env, LocalBoxFuture};
use std::cell::RefCell;
use std::rc::Rc;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DetachedSpawn {
    pub env: Env,
    /// `env.HOME` when `None`.
    pub cwd: Option<String>,
    /// Output (stdout and stderr) is appended here (created 0600).
    pub log_path: String,
}

/// Where the Android tooling runs. `proc_stat`, `environ` and `cmdline` are its [`ProcSource`] part.
#[async_trait(?Send)]
pub trait DeviceExecutor: ProcSource {
    /// `local`, or `box:<boxId>` (log lines).
    fn r#where(&self) -> &str;
    /// Runs a program to completion (no shell).
    fn exec(&self) -> ExecFn;
    /// Start a program in its own session (survives this daemon and the box link); resolves its pid, which is also its process
    /// group.
    async fn spawn_detached(&self, command: &str, args: &[String], options: DetachedSpawn) -> rt::Result<i64>;
    /// A small text file, or `None` when it cannot be read.
    async fn read_text(&self, path: &str) -> rt::Result<Option<String>>;
    /// Write a file atomically (parent dirs made); `mode` 0644 when `None`.
    async fn write_text(&self, path: &str, text: &str, mode: Option<u32>) -> rt::Result<()>;
    async fn exists(&self, path: &str) -> rt::Result<bool>;
    /// `mkdir -p`.
    async fn mkdir(&self, path: &str, mode: Option<u32>) -> rt::Result<()>;
    /// `rm -rf`.
    async fn remove(&self, path: &str) -> rt::Result<()>;
    async fn rename(&self, from: &str, to: &str) -> rt::Result<()>;
    /// Entry names; empty when the dir is missing.
    async fn list(&self, path: &str) -> rt::Result<Vec<String>>;
    /// Every live process's stat (one pass).
    async fn proc_stats(&self) -> rt::Result<Vec<ProcStat>>;
    /// Signal a process group (falling back to the pid when it is > 1); false when nothing was signalled.
    async fn signal(&self, pgid: Option<i64>, pid: i64, signal: Signal) -> rt::Result<bool>;
    /// `/proc/net/tcp` and `tcp6` rows.
    async fn tcp_rows(&self) -> rt::Result<Vec<TcpRow>>;
    /// Whether nothing listens on `port` there now.
    async fn is_port_free(&self, port: i64) -> rt::Result<bool>;
    /// A port nothing listens on there now (the hub's).
    async fn pick_free_port(&self) -> rt::Result<i64>;
    /// `MemAvailable`, in bytes; `None` when unreadable.
    async fn mem_available(&self) -> rt::Result<Option<i64>>;
    /// Makes a pinned, checksummed download to a path there.
    fn download(&self) -> DownloadFn;
}

/// Whether nothing listens on 127.0.0.1:`port` now (local).
pub async fn is_local_port_free(port: i64) -> bool {
    todo!()
}

/// A free port the OS picks (local).
pub async fn pick_local_free_port() -> rt::Result<i64> {
    todo!()
}

/// A replacement of [`LocalExecutor`]'s `spawn_detached`: `(command, args, options)` → the pid.
pub type SpawnDetachedFn = Rc<dyn Fn(String, Vec<String>, DetachedSpawn) -> LocalBoxFuture<'static, rt::Result<i64>>>;

/// This machine: the type of [`local_executor`].
#[derive(Default)]
pub struct LocalExecutor {
    spawn_detached: RefCell<Option<SpawnDetachedFn>>,
}
impl LocalExecutor {
    /// `t.mock.method(LOCAL_EXECUTOR, "spawnDetached", f)`, for tests: every user of this thread's executor spawns through `f`,
    /// whenever it took the executor. `None` restores the real one.
    pub fn mock_spawn_detached(&self, f: Option<SpawnDetachedFn>) {
        *self.spawn_detached.borrow_mut() = f;
    }
}

thread_local!(static LOCAL_EXECUTOR: Rc<LocalExecutor> = Rc::default());

/// `LOCAL_EXECUTOR`: this machine. The same object for the whole thread.
pub fn local_executor() -> Rc<LocalExecutor> {
    LOCAL_EXECUTOR.with(Rc::clone)
}

#[async_trait(?Send)]
impl ProcSource for LocalExecutor {
    async fn proc_stat(&self, pid: i64) -> rt::Result<Option<ProcStat>> {
        Ok(read_proc_stat(pid).await)
    }
    async fn environ(&self, pid: i64) -> rt::Result<Option<Env>> {
        Ok(read_environ(pid).await)
    }
    async fn cmdline(&self, pid: i64) -> rt::Result<Vec<String>> {
        Ok(read_cmdline(pid).await)
    }
}

#[async_trait(?Send)]
impl DeviceExecutor for LocalExecutor {
    fn r#where(&self) -> &str {
        "local"
    }
    fn exec(&self) -> ExecFn {
        exec_file_fn()
    }
    async fn spawn_detached(&self, command: &str, args: &[String], options: DetachedSpawn) -> rt::Result<i64> {
        todo!()
    }
    async fn read_text(&self, path: &str) -> rt::Result<Option<String>> {
        todo!()
    }
    async fn write_text(&self, path: &str, text: &str, mode: Option<u32>) -> rt::Result<()> {
        todo!()
    }
    async fn exists(&self, path: &str) -> rt::Result<bool> {
        todo!()
    }
    async fn mkdir(&self, path: &str, mode: Option<u32>) -> rt::Result<()> {
        todo!()
    }
    async fn remove(&self, path: &str) -> rt::Result<()> {
        todo!()
    }
    async fn rename(&self, from: &str, to: &str) -> rt::Result<()> {
        todo!()
    }
    async fn list(&self, path: &str) -> rt::Result<Vec<String>> {
        todo!()
    }
    async fn proc_stats(&self) -> rt::Result<Vec<ProcStat>> {
        Ok(list_proc_stats().await)
    }
    async fn signal(&self, pgid: Option<i64>, pid: i64, signal: Signal) -> rt::Result<bool> {
        todo!()
    }
    async fn tcp_rows(&self) -> rt::Result<Vec<TcpRow>> {
        todo!()
    }
    async fn is_port_free(&self, port: i64) -> rt::Result<bool> {
        Ok(is_local_port_free(port).await)
    }
    async fn pick_free_port(&self) -> rt::Result<i64> {
        pick_local_free_port().await
    }
    async fn mem_available(&self) -> rt::Result<Option<i64>> {
        Ok(read_mem_available().await)
    }
    fn download(&self) -> DownloadFn {
        download_pinned_fn()
    }
}
