//! Port of apps/daemon/src/devices/android/procs.ts: Linux `/proc` reads for the local Android host. Is a recorded pid still the
//! process we started (its environment names this appdir), its process group, its CPU time (golden-snapshot settle), its children
//! (hub capture sessions), and the loopback connections on a port (hub viewers). Parsers are pure and tested; the readers swallow
//! errors (a vanished pid reads as gone).
use super::emulator::ProcessMarker;
use async_trait::async_trait;
use rt::Env;
use rt::abort::AbortSignal;
use rt::process::Signal;

/// Where `/proc` is read: this machine by default, or a box's executor (`executor.rs`), whose reads fail when the box cannot be
/// reached (an unreachable box never reads as "the process is gone").
///
/// Every `DeviceExecutor` is one: `Some(executor.as_ref() as &dyn ProcSource)`.
#[async_trait(?Send)]
pub trait ProcSource {
    async fn proc_stat(&self, pid: i64) -> rt::Result<Option<ProcStat>>;
    /// The process's environment, or `None` when unreadable.
    async fn environ(&self, pid: i64) -> rt::Result<Option<Env>>;
    /// Its argv; empty when unreadable.
    async fn cmdline(&self, pid: i64) -> rt::Result<Vec<String>>;
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProcStat {
    pub pid: i64,
    pub comm: String,
    /// R, S, D, Z, T, …
    pub state: String,
    pub ppid: i64,
    pub pgrp: i64,
    /// utime + stime, in clock ticks.
    pub cpu_ticks: i64,
    /// When it started, in clock ticks after boot (field 22): a pid's identity across reuse.
    pub start_ticks: Option<i64>,
}

/// `/proc/<pid>/stat` (the comm may hold spaces and parentheses: split after the last `)`).
pub fn parse_proc_stat(text: &str) -> Option<ProcStat> {
    todo!()
}

/// This machine's `/proc/<pid>/stat`.
pub async fn read_proc_stat(pid: i64) -> Option<ProcStat> {
    todo!()
}

/// Alive and not a zombie. Fails only when `on` does.
pub async fn is_process_alive(pid: i64, on: Option<&dyn ProcSource>) -> rt::Result<bool> {
    todo!()
}

/// This machine's `/proc/<pid>/cmdline`, empty arguments left out.
pub async fn read_cmdline(pid: i64) -> Vec<String> {
    todo!()
}

/// The process's environment (same-user processes only), or `None` when unreadable.
pub async fn read_environ(pid: i64) -> Option<Env> {
    todo!()
}

/// Whether `pid` runs with `marker` in its environment and its argv contains every `argv_includes` (the pid was not reused). Fails
/// only when `on` does.
pub async fn process_matches(pid: i64, marker: &ProcessMarker, argv_includes: &[&str], on: Option<&dyn ProcSource>) -> rt::Result<bool> {
    todo!()
}

/// Every pid now.
pub async fn list_pids() -> Vec<i64> {
    todo!()
}

/// Every live process's stat (one pass over /proc).
pub async fn list_proc_stats() -> Vec<ProcStat> {
    todo!()
}

/// The live descendants of `pid` in a process list, breadth first.
pub fn descendants_of(pid: i64, stats: &[ProcStat]) -> Vec<&ProcStat> {
    todo!()
}

/// Signal a process group (falling back to the pid alone); false when nothing was signalled.
pub fn signal_group(pgid: Option<i64>, pid: i64, signal: Signal) -> bool {
    todo!()
}

/// Resolves once `pid` exited (true) or `timeout_ms` passed (false). Polls (200 ms when `poll_ms` is `None`): the pid may not be
/// our child. Fails only when `on` does.
pub async fn wait_for_exit(pid: i64, timeout_ms: i64, poll_ms: Option<i64>, on: Option<&dyn ProcSource>) -> rt::Result<bool> {
    todo!()
}

/// Sleep, rejecting with the abort's reason once `signal` aborts.
pub async fn delay(ms: i64, signal: Option<&AbortSignal>) -> rt::Result<()> {
    todo!()
}

// /proc/net/tcp

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TcpRow {
    /// Hex, as the kernel prints it.
    pub local_address: String,
    pub local_port: i64,
    pub remote_address: String,
    pub remote_port: i64,
    /// Hex state: `01` ESTABLISHED, `0A` LISTEN.
    pub state: String,
}

/// `/proc/net/tcp` (IPv4) rows.
pub fn parse_proc_net_tcp(text: &str) -> Vec<TcpRow> {
    todo!()
}

/// Established connections accepted on `port` (the server side of each).
pub fn established_on_port(rows: &[TcpRow], port: i64) -> i64 {
    todo!()
}

/// `MemAvailable` from `/proc/meminfo`, in bytes; `None` when unreadable.
pub fn parse_mem_available(text: &str) -> Option<i64> {
    todo!()
}

/// This machine's `MemAvailable`, in bytes.
pub async fn read_mem_available() -> Option<i64> {
    todo!()
}
