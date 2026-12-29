//! Port of apps/daemon/src/devices/android/procs.ts: Linux `/proc` reads for the local Android host. Is a recorded pid still the
//! process we started (its environment names this appdir), its process group, its CPU time (golden-snapshot settle), its children
//! (hub capture sessions), and the loopback connections on a port (hub viewers). Parsers are pure and tested; the per-process
//! readers answer "gone" only for a pid that vanished or is another user's, and fail when `/proc` cannot be read (out of file
//! descriptors).
use super::emulator::ProcessMarker;
use async_trait::async_trait;
use futures::{StreamExt, TryStreamExt};
use rt::Env;
use rt::abort::AbortSignal;
use rt::process::Signal;
use rt::{fs, num, str16};
use std::collections::HashMap;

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
    let open = text.find('(')?;
    let close = text.rfind(')')?;
    if close < open {
        return None;
    }
    let pid = num::number(str16::trim(&text[..open]));
    let rest = rt::re!(r"\s+").split(str16::trim(&text[close + 1..]));
    // rest[0] = state (field 3), rest[1] = ppid (4), rest[2] = pgrp (5), rest[11] = utime (14), rest[12] = stime (15), rest[19] = starttime (22)
    let nums = [1, 2, 11, 12].map(|at: usize| rest.get(at).map_or(f64::NAN, |field| num::number(field)));
    if !num::is_integer(pid) || rest.len() < 13 || nums.iter().any(|n| !n.is_finite()) {
        return None;
    }
    let start = rest.get(19).map_or(f64::NAN, |field| num::number(field));
    Some(ProcStat {
        pid: pid as i64,
        comm: text[open + 1..close].to_owned(),
        state: rest.first().copied().unwrap_or_default().to_owned(),
        ppid: nums[0] as i64,
        pgrp: nums[1] as i64,
        cpu_ticks: (nums[2] + nums[3]) as i64,
        start_ticks: (num::is_integer(start) && start >= 0.0).then_some(start as i64),
    })
}

/// How many processes one pass over `/proc` reads at once (each holds a file descriptor).
const PROC_READ_CONCURRENCY: usize = 24;

/// A file of `/proc/<pid>`, or `None` when the process is gone or another user's. Any other failure says nothing about the process.
async fn read_proc_file(pid: i64, name: &str) -> rt::Result<Option<String>> {
    match fs::read_file_to_string(&format!("/proc/{pid}/{name}")).await {
        Ok(text) => Ok(Some(text)),
        Err(error) if matches!(error.code(), Some("ENOENT" | "ESRCH" | "EACCES" | "EPERM")) => Ok(None),
        Err(error) => Err(error),
    }
}

/// This machine's `/proc/<pid>/stat`.
pub async fn read_proc_stat(pid: i64) -> rt::Result<Option<ProcStat>> {
    Ok(read_proc_file(pid, "stat").await?.and_then(|text| parse_proc_stat(&text)))
}

/// Alive and not a zombie. Fails when `/proc` cannot be read.
pub async fn is_process_alive(pid: i64, on: Option<&dyn ProcSource>) -> rt::Result<bool> {
    if pid <= 1 {
        return Ok(false);
    }
    let stat = match on {
        Some(on) => on.proc_stat(pid).await?,
        None => read_proc_stat(pid).await?,
    };
    Ok(stat.is_some_and(|stat| stat.state != "Z" && stat.state != "X"))
}

/// This machine's `/proc/<pid>/cmdline`, empty arguments left out.
pub async fn read_cmdline(pid: i64) -> rt::Result<Vec<String>> {
    let text = read_proc_file(pid, "cmdline").await?.unwrap_or_default();
    Ok(text.split('\0').filter(|arg| !arg.is_empty()).map(String::from).collect())
}

/// The process's environment (same-user processes only), or `None` when it is gone or another user's.
pub async fn read_environ(pid: i64) -> rt::Result<Option<Env>> {
    let Some(raw) = read_proc_file(pid, "environ").await? else { return Ok(None) };
    let mut env = Env::new();
    for entry in raw.split('\0') {
        if let Some((key, value)) = entry.split_once('=')
            && !key.is_empty()
        {
            env.insert(key.to_owned(), value.to_owned());
        }
    }
    Ok(Some(env))
}

/// Whether `pid` runs with `marker` in its environment and its argv contains every `argv_includes` (the pid was not reused). Fails
/// when `/proc` cannot be read.
pub async fn process_matches(pid: i64, marker: &ProcessMarker, argv_includes: &[&str], on: Option<&dyn ProcSource>) -> rt::Result<bool> {
    if !is_process_alive(pid, on).await? {
        return Ok(false);
    }
    let env = match on {
        Some(on) => on.environ(pid).await?,
        None => read_environ(pid).await?,
    };
    if env.is_none_or(|env| env.get(&marker.key) != Some(&marker.value)) {
        return Ok(false);
    }
    if argv_includes.is_empty() {
        return Ok(true);
    }
    let argv = match on {
        Some(on) => on.cmdline(pid).await?,
        None => read_cmdline(pid).await?,
    };
    Ok(argv_includes.iter().all(|part| argv.iter().any(|arg| arg.contains(part))))
}

/// Every pid now; none on a system without `/proc`.
pub async fn list_pids() -> rt::Result<Vec<i64>> {
    match fs::readdir("/proc").await {
        Ok(names) => Ok(names.iter().filter(|name| rt::re!(r"^\d+$").test(name)).map(|name| num::number(name) as i64).collect()),
        Err(error) if error.code() == Some("ENOENT") => Ok(Vec::new()),
        Err(error) => Err(error),
    }
}

/// Every live process's stat (one pass over /proc).
pub async fn list_proc_stats() -> rt::Result<Vec<ProcStat>> {
    let reads = list_pids().await?.into_iter().map(read_proc_stat);
    let stats: Vec<Option<ProcStat>> = futures::stream::iter(reads).buffered(PROC_READ_CONCURRENCY).try_collect().await?;
    Ok(stats.into_iter().flatten().filter(|stat| stat.state != "Z").collect())
}

/// The live descendants of `pid` in a process list, breadth first.
pub fn descendants_of(pid: i64, stats: &[ProcStat]) -> Vec<&ProcStat> {
    let mut children: HashMap<i64, Vec<&ProcStat>> = HashMap::new();
    for stat in stats {
        children.entry(stat.ppid).or_default().push(stat);
    }
    let mut found = Vec::new();
    let mut queue = std::collections::VecDeque::from([pid]);
    while let Some(parent) = queue.pop_front() {
        for child in children.get(&parent).into_iter().flatten() {
            found.push(*child);
            queue.push_back(child.pid);
        }
    }
    found
}

/// Signal a process group (falling back to the pid alone); false when nothing was signalled.
pub fn signal_group(pgid: Option<i64>, pid: i64, signal: Signal) -> bool {
    if let Some(pgid) = pgid
        && pgid > 1
        && rt::process::kill(-pgid, signal).is_ok()
    {
        return true;
    }
    // the group is gone: try the pid
    rt::process::kill(pid, signal).is_ok()
}

/// Resolves once `pid` exited (true) or `timeout_ms` passed (false). Polls (200 ms when `poll_ms` is `None`): the pid may not be
/// our child. Fails when `/proc` cannot be read.
pub async fn wait_for_exit(pid: i64, timeout_ms: i64, poll_ms: Option<i64>, on: Option<&dyn ProcSource>) -> rt::Result<bool> {
    let deadline = rt::time::now_ms() + timeout_ms;
    while rt::time::now_ms() < deadline {
        if !is_process_alive(pid, on).await? {
            return Ok(true);
        }
        delay(poll_ms.unwrap_or(200), None).await?;
    }
    Ok(!is_process_alive(pid, on).await?)
}

/// Sleep, rejecting with the abort's reason once `signal` aborts.
pub async fn delay(ms: i64, signal: Option<&AbortSignal>) -> rt::Result<()> {
    let Some(signal) = signal else {
        rt::time::sleep(ms).await;
        return Ok(());
    };
    match rt::time::timeout(ms, signal.wait()).await {
        Some(reason) => Err(reason),
        None => Ok(()),
    }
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
    let mut rows = Vec::new();
    for line in text.split('\n').skip(1) {
        let fields = rt::re!(r"\s+").split(str16::trim(line));
        let [_, local, remote, state, ..] = fields[..] else { continue };
        let (mut local, mut remote) = (local.split(':'), remote.split(':'));
        let mut part = |of: &mut std::str::Split<'_, char>| of.next().filter(|text| !text.is_empty()).map(String::from);
        let (Some(la), Some(lp), Some(ra), Some(rp)) = (part(&mut local), part(&mut local), part(&mut remote), part(&mut remote)) else { continue };
        rows.push(TcpRow { local_address: la, local_port: num::parse_int(&lp, 16) as i64, remote_address: ra, remote_port: num::parse_int(&rp, 16) as i64, state: state.to_uppercase() });
    }
    rows
}

/// Established connections accepted on `port` (the server side of each).
pub fn established_on_port(rows: &[TcpRow], port: i64) -> i64 {
    rows.iter().filter(|row| row.state == "01" && row.local_port == port).count() as i64
}

/// `MemAvailable` from `/proc/meminfo`, in bytes; `None` when unreadable.
pub fn parse_mem_available(text: &str) -> Option<i64> {
    let found = rt::re!(r"^MemAvailable:\s+(\d+)\s+kB", "m").exec(text)?;
    Some((num::number(found.str(1)) * 1024.0) as i64)
}

/// This machine's `MemAvailable`, in bytes.
pub async fn read_mem_available() -> Option<i64> {
    parse_mem_available(&fs::read_file_to_string("/proc/meminfo").await.ok()?)
}

#[cfg(test)]
#[path = "procs_test.rs"]
mod procs_test;
