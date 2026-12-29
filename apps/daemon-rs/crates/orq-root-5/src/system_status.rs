//! Port of apps/daemon/src/system-status.ts
//!
//! Host observability for a headless VPS: CPU/memory/disk/network, every user-space process on the host with the tree that belongs to THIS
//! daemon marked `managed` (its own children plus every tmux session pane and their descendants, and whatever a provider CLI left behind),
//! and the TCP ports the managed processes listen on. A kill target is a managed process or any other process of the daemon's own user,
//! never the daemon, the tmux server, the agent host or a process they run under. Other users' processes are listed read-only.
//!
//! Linux-only by construction: everything here reads `/proc`. Elsewhere every read returns a `supported: false` payload with zeroed or
//! unknown data.
//!
//! Every per-source read is best-effort: `/proc` entries appear and vanish between the directory scan and the per-pid read, so an ENOENT
//! (or an EACCES on another user's process) skips that entry instead of failing the request.
use crate::tmux::Tmux;
use futures::stream::{FuturesUnordered, StreamExt};
use indexmap::{IndexMap, IndexSet};
use orq_agent_host_support_2::agent_host::support::leftover_processes::AGENT_LAUNCH_ENV_VAR;
use orq_api_5::api_pkg::{
    KillProcessErrorCode, KillProcessSignal, SystemCpuLoad, SystemDiskIoRates, SystemHostInfo, SystemMemory, SystemNetworkRates, SystemPortInfo,
    SystemPortsResponse, SystemProcessDetailsResponse, SystemProcessInfo, SystemProcessRole, SystemProcessState, SystemProcessesResponse,
    SystemProcessesScope, SystemResourcesResponse, SystemWorkspacesDisk,
};
use rt::fs::{self, Encoding};
use rt::json::Value;
use rt::time::{monotonic_ms, now_ms};
use rt::{Promise, Result, os, process, re, str16};
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, VecDeque};
use std::rc::Rc;

/// True when this host exposes the `/proc` interfaces every read below depends on.
pub const SYSTEM_STATUS_SUPPORTED: bool = cfg!(target_os = "linux");

/// How long a resources snapshot is reused: resources are computed on demand, and this keeps a page full of pollers from re-reading /proc
/// on every request.
const RESOURCES_CACHE_MS: i64 = 2500;
/// How long the /proc process snapshot (and the tree derived from it) is reused: `processes()` and `ports()` are the two heavy readers and
/// a status panel polls both.
const SNAPSHOT_CACHE_MS: i64 = 2000;
/// Beyond this gap the stored CPU baseline is thrown away and a fresh short interval is measured instead.
const CPU_STALE_INTERVAL_MS: i64 = 30_000;
/// Spacing of the two samples taken when the stored baseline was too old.
const CPU_RESAMPLE_DELAY_MS: i64 = 200;
/// Ceiling on concurrent `/proc` reads: an unbounded fan-out over thousands of pids opens that many handles at once and stalls every other
/// request that needs disk.
const PROC_READ_CONCURRENCY: usize = 24;
/// Caps both the descent from a root and the ancestor walk in the kill guard; bounds the walk if a racy reused-pid snapshot ever produced a
/// parent-chain cycle.
const MAX_DEPTH: usize = 64;

/// The kernel's USER_HZ, the unit of every tick count /proc exposes to user space. Fixed at 100 on every mainstream architecture; only
/// `started_at` depends on it.
const USER_HZ: i64 = 100;
/// How long the uid → user name map from /etc/passwd is reused.
const PASSWD_CACHE_MS: i64 = 5 * 60_000;
/// PF_KTHREAD in the `flags` field of /proc/<pid>/stat (include/linux/sched.h).
const PF_KTHREAD: i64 = 0x0020_0000;
/// The least time between two process scans that are diffed for rates. Two scans can overlap (the kill guard's fresh one beside a poll) and
/// finish milliseconds apart; a delta over that sliver is noise, not a rate.
const MIN_SAMPLE_INTERVAL_MS: i64 = 1000;

/// A pid [`SystemStatusService::kill`] must refuse.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProtectedPid {
    pub pid: i64,
    /// What a refusal calls it.
    pub label: String,
    /// Shown on its row, and shields what it runs under.
    pub role: Option<SystemProcessRole>,
}

/// What [`SystemStatusService::new`] takes. An optional supplier that fails yields nothing.
#[derive(Clone)]
pub struct SystemStatusOptions {
    /// Volume to report disk usage for: the file-browser sandbox root, read per request (a running daemon can move it).
    pub fs_root: Rc<dyn Fn() -> String>,
    /// Socket of the dedicated tmux server that owns session panes.
    pub tmux_socket: String,
    /// Ids of the sessions the daemon currently tracks (labels tree nodes).
    pub list_session_ids: Rc<dyn Fn() -> IndexSet<String>>,
    /// Extra pids `kill` must refuse, alongside the daemon and the tmux server: infrastructure that happens to sit in the daemon's own tree
    /// (today the agent host). Read at kill time (not construction): the set changes as things respawn.
    pub protected_pids: Option<Rc<dyn Fn() -> Result<Vec<ProtectedPid>>>>,
    /// Extra tree ROOTS to descend from, beyond this process and the `orq-*` tmux panes: today the agent host,
    /// whose service session `pane_pids()` deliberately excludes. The host pid itself stays in `protected_pids`; only its
    /// descendants become reachable.
    pub extra_root_pids: Option<Rc<dyn Fn() -> Result<Vec<i64>>>>,
}

/// A process with a parent: a row the tree walks read.
pub trait HasParent {
    fn ppid(&self) -> i64;
}
/// A parent pid alone.
impl HasParent for i64 {
    fn ppid(&self) -> i64 {
        *self
    }
}

/// The pids of a tree, or the roots to grow one from, each with the session it belongs to (`None`: no session of its own).
pub type SessionTree = IndexMap<i64, Option<String>>;

/// A `/proc/<pid>` snapshot row.
#[derive(Clone, Debug, PartialEq)]
struct ProcSnapshot {
    pid: i64,
    ppid: i64,
    name: String,
    cmdline: String,
    rss_bytes: i64,
    /// The real uid, when the status names one: only our own processes' environments are read.
    uid: Option<i64>,
    /// From /proc/<pid>/stat; absent when that read failed (the row is still listed).
    stat: Option<ProcStatDetail>,
    /// Cumulative block I/O, read only for our own uid (the kernel refuses the rest).
    io: Option<ProcIo>,
}
impl HasParent for ProcSnapshot {
    fn ppid(&self) -> i64 {
        self.ppid
    }
}

/// Aggregate jiffies of the `cpu ` line of /proc/stat.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CpuSample {
    pub total: i64,
    pub idle: i64,
}

/// The per-process fields of /proc/<pid>/stat the process table shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProcStatDetail {
    /// PF_KTHREAD is set: a kernel thread, not a process anyone ran.
    pub kernel_thread: bool,
    pub state: SystemProcessState,
    pub ppid: i64,
    /// utime + stime, in USER_HZ ticks.
    pub cpu_ticks: i64,
    pub threads: i64,
    /// Ticks after boot.
    pub starttime: i64,
}

/// Cumulative bytes read and written: one process's, or the whole disks'.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ProcIo {
    pub read_bytes: i64,
    pub write_bytes: i64,
}

/// [`parse_mem_info`]'s answer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MemInfo {
    pub total_bytes: i64,
    pub available_bytes: i64,
}

/// [`parse_proc_status`]'s answer.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProcStatus {
    pub name: String,
    pub ppid: i64,
    pub rss_bytes: i64,
    pub uid: Option<i64>,
}

/// [`launch_marker_of`]'s answer.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LaunchMarker {
    pub launch_id: String,
    /// The chat it was launched for.
    pub session_id: Option<String>,
}

/// ppid + starttime of a process.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ProcIdentity {
    pub ppid: i64,
    pub starttime: i64,
}

/// [`parse_net_dev`]'s answer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct NetCounters {
    pub rx_bytes: i64,
    pub tx_bytes: i64,
}

/// [`decode_proc_net_address`]'s answer.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProcNetAddress {
    pub address: String,
    pub port: i64,
}

/// A LISTEN row of /proc/net/tcp[6].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ListeningSocket {
    pub address: String,
    pub port: i64,
    pub inode: i64,
}

// Pure parsers (unit-tested without /proc)

/// `line.trim().split(/\s+/)`: one empty word for a blank line.
fn words(line: &str) -> Vec<&str> {
    let line = str16::trim(line);
    if line.is_empty() { vec![line] } else { line.split(str16::is_whitespace).filter(|word| !word.is_empty()).collect() }
}

/// `Number(words[index])`, NaN for a missing word.
fn number(words: &[&str], index: usize) -> f64 {
    words.get(index).map_or(f64::NAN, |word| rt::num::number(word))
}

/// A finite number, whole in every file read here.
fn finite(n: f64) -> Option<i64> {
    n.is_finite().then_some(n as i64)
}

/// A `Number.isInteger` number.
fn integer(n: f64) -> Option<i64> {
    rt::num::is_integer(n).then_some(n as i64)
}

/// The words of /proc/<pid>/stat after its last ")": field 3 (`state`) is index 0.
fn stat_fields(content: &str) -> Option<Vec<&str>> {
    Some(words(&content[content.rfind(')')? + 1..]))
}

/// Sum the aggregate `cpu ` line of /proc/stat. `idle` counts iowait too (procps' convention): a process blocked on I/O is not consuming
/// the CPU. `total` leaves out the last two fields (guest, guest_nice): the kernel already counts them in user and nice.
pub fn parse_cpu_sample(content: &str) -> Option<CpuSample> {
    let line = content.split('\n').find(|line| line.starts_with("cpu "))?;
    let words = words(line);
    let fields: Option<Vec<i64>> = (1..words.len()).map(|index| finite(number(&words, index))).collect();
    let fields = fields.filter(|fields| fields.len() >= 4)?;
    Some(CpuSample { total: fields.iter().take(8).sum(), idle: fields.get(3)? + fields.get(4).unwrap_or(&0) })
}

/// Busy share (whole percent) of the jiffies between two /proc/stat samples, or `None` if unusable.
pub fn cpu_percent_from_samples(previous: CpuSample, current: CpuSample) -> Option<f64> {
    let total_delta = current.total - previous.total;
    if total_delta <= 0 {
        return None;
    }
    let idle_delta = (current.idle - previous.idle).max(0).min(total_delta);
    Some(rt::num::round((total_delta - idle_delta) as f64 / total_delta as f64 * 100.0))
}

/// MemTotal + MemAvailable from /proc/meminfo, in bytes. MemAvailable (not MemFree) is what could actually be handed to a new process:
/// MemFree counts reclaimable page cache as used. Pre-3.14 kernels have no MemAvailable: MemFree there.
pub fn parse_mem_info(content: &str) -> Option<MemInfo> {
    let mut values: HashMap<&str, i64> = HashMap::new();
    for line in content.split('\n') {
        if let Some(found) = re!(r"^(\w+):\s+(\d+)\s*kB$").exec(str16::trim(line)) {
            values.insert(found.str(1), (rt::num::number(found.str(2)) * 1024.0) as i64);
        }
    }
    let available = values.get("MemAvailable").or_else(|| values.get("MemFree"));
    Some(MemInfo { total_bytes: *values.get("MemTotal")?, available_bytes: *available? })
}

/// Name/PPid/VmRSS (and the real uid) from /proc/<pid>/status. Preferred over /proc/<pid>/stat: it carries the RSS in kB and needs none of
/// stat's "comm may contain spaces and parentheses" handling.
pub fn parse_proc_status(content: &str) -> Option<ProcStatus> {
    let (mut name, mut ppid, mut rss_bytes, mut uid) = (None, None, 0, None);
    for line in content.split('\n') {
        if let Some(value) = line.strip_prefix("Name:").filter(|_| name.is_none()) {
            name = Some(str16::trim(value));
        } else if let Some(value) = line.strip_prefix("PPid:").filter(|_| ppid.is_none()) {
            ppid = integer(rt::num::number(value));
        } else if let Some(value) = line.strip_prefix("VmRSS:") {
            rss_bytes = finite(rt::num::number(&re!(r"kB$", "i").replace(value, "")) * 1024.0).unwrap_or(0);
        } else if let Some(value) = line.strip_prefix("Uid:").filter(|_| uid.is_none()) {
            // Real, effective, saved, filesystem: the first is the owner.
            uid = integer(number(&words(value), 0));
        }
    }
    Some(ProcStatus { name: name?.to_owned(), ppid: ppid?, rss_bytes, uid })
}

/// The agent host's launch marker in a NUL-separated /proc/<pid>/environ (`ORQUESTER_AGENT_LAUNCH=<one value per provider launch>`, which
/// every process a provider CLI starts inherits) and the chat it was launched for (`ORQUESTER_SESSION_ID`). `None` without a non-empty
/// marker.
pub fn launch_marker_of(environ: &str) -> Option<LaunchMarker> {
    let (mut launch_id, mut session_id) = (None, None);
    for entry in environ.split('\0') {
        if let Some(value) = entry.strip_prefix(AGENT_LAUNCH_ENV_VAR).and_then(|rest| rest.strip_prefix('=')).filter(|_| launch_id.is_none()) {
            launch_id = Some(value);
        } else if let Some(value) = entry.strip_prefix("ORQUESTER_SESSION_ID=").filter(|_| session_id.is_none()) {
            session_id = Some(value);
        }
    }
    let launch_id = launch_id.filter(|id| !id.is_empty())?.to_owned();
    Some(LaunchMarker { launch_id, session_id: session_id.filter(|id| !id.is_empty()).map(str::to_owned) })
}

/// ppid (field 4) and starttime (field 22) of /proc/<pid>/stat: the identity re-check the kill guard runs against its snapshot. Field 2
/// (`comm`) may itself contain spaces AND parentheses, so the split starts after its LAST ")".
pub fn parse_proc_stat(content: &str) -> Option<ProcIdentity> {
    let fields = stat_fields(content)?;
    Some(ProcIdentity { ppid: integer(number(&fields, 1))?, starttime: finite(number(&fields, 19))? })
}

/// The one-letter state of /proc/<pid>/stat as a named state.
pub fn process_state_of(code: &str) -> SystemProcessState {
    match code {
        "R" => SystemProcessState::Running,
        "S" => SystemProcessState::Sleeping,
        "D" => SystemProcessState::DiskWait,
        "T" | "t" => SystemProcessState::Stopped,
        "Z" | "X" => SystemProcessState::Zombie,
        "I" => SystemProcessState::Idle,
        _ => SystemProcessState::Other,
    }
}

/// State, ppid, the kernel-thread flag (field 9), CPU ticks (fields 14 and 15), thread count (field 20) and starttime (field 22) of
/// /proc/<pid>/stat, split as in [`parse_proc_stat`].
pub fn parse_proc_stat_detail(content: &str) -> Option<ProcStatDetail> {
    let fields = stat_fields(content)?;
    let state = fields.first().filter(|state| !state.is_empty())?;
    let ppid = integer(number(&fields, 1))?;
    let field = |index| finite(number(&fields, index));
    let (flags, utime, stime) = (field(6)?, field(11)?, field(12)?);
    Some(ProcStatDetail {
        kernel_thread: flags & PF_KTHREAD != 0,
        state: process_state_of(state),
        ppid,
        cpu_ticks: utime + stime,
        threads: field(17)?,
        starttime: field(19)?,
    })
}

/// `read_bytes`/`write_bytes` of /proc/<pid>/io: bytes that actually reached the block layer, unlike `rchar`/`wchar`.
pub fn parse_proc_io(content: &str) -> Option<ProcIo> {
    let (mut read_bytes, mut write_bytes) = (None, None);
    for line in content.split('\n') {
        if let Some(value) = line.strip_prefix("read_bytes:") {
            read_bytes = Some(rt::num::number(value));
        } else if let Some(value) = line.strip_prefix("write_bytes:") {
            write_bytes = Some(rt::num::number(value));
        }
    }
    Some(ProcIo { read_bytes: finite(read_bytes?)?, write_bytes: finite(write_bytes?)? })
}

/// Interfaces whose traffic is not the host's own wire traffic: loopback, and devices stacked on a physical interface (veth pairs, bridges,
/// bonds, VLANs, overlays and tunnels) whose bytes ALSO cross it (counting both would double them).
pub fn is_virtual_interface(name: &str) -> bool {
    re!(r"^(lo|veth|docker|podman|br|[a-z]+br\d|bond|team|vlan|cni|flannel|cali|vxlan|tailscale|tun|tap|wg|zt)|\.\d+$").test(name)
}

/// Summed rx/tx bytes of /proc/net/dev over every non-virtual interface.
pub fn parse_net_dev(content: &str) -> Option<NetCounters> {
    let mut sum = NetCounters::default();
    let mut seen = false;
    for line in content.split('\n').skip(2) {
        let Some((name, counters)) = line.split_once(':') else {
            continue;
        };
        let fields = words(counters);
        if is_virtual_interface(str16::trim(name)) {
            continue;
        }
        if let (Some(rx_bytes), Some(tx_bytes)) = (finite(number(&fields, 0)), finite(number(&fields, 8))) {
            sum.rx_bytes += rx_bytes;
            sum.tx_bytes += tx_bytes;
            seen = true;
        }
    }
    seen.then_some(sum)
}

/// Bytes read/written by whole disks in /proc/diskstats. Partitions and the device-mapper volumes stacked on a disk are skipped: their I/O
/// is the same I/O the disk below already counts. Sectors here are always 512 bytes.
pub fn parse_disk_stats(content: &str) -> Option<ProcIo> {
    let mut sum = ProcIo::default();
    let mut seen = false;
    for line in content.split('\n') {
        let fields = words(line);
        // A whole block device: not a partition, loop, ram, zram, device-mapper or optical drive.
        if !re!(r"^(sd[a-z]+|vd[a-z]+|xvd[a-z]+|hd[a-z]+|nvme\d+n\d+|mmcblk\d+)$").test(fields.get(2).unwrap_or(&"")) {
            continue;
        }
        if let (Some(sectors_read), Some(sectors_written)) = (finite(number(&fields, 5)), finite(number(&fields, 9))) {
            sum.read_bytes += sectors_read * 512;
            sum.write_bytes += sectors_written * 512;
            seen = true;
        }
    }
    seen.then_some(sum)
}

/// uid → name from /etc/passwd; malformed lines are skipped.
pub fn parse_passwd(content: &str) -> IndexMap<i64, String> {
    let mut users = IndexMap::new();
    for line in content.split('\n') {
        let mut fields = line.split(':');
        let (name, raw_uid) = (fields.next().unwrap_or_default(), fields.nth(1).unwrap_or_default());
        if name.is_empty() || raw_uid.is_empty() {
            continue;
        }
        if let Some(uid) = integer(rt::num::number(raw_uid)) {
            users.entry(uid).or_insert_with(|| name.to_owned());
        }
    }
    users
}

/// The `btime` line of /proc/stat: boot time in epoch seconds.
pub fn parse_boot_time(content: &str) -> Option<i64> {
    let value = content.split('\n').find_map(|line| line.strip_prefix("btime "))?;
    finite(rt::num::number(value)).filter(|value| *value > 0)
}

/// The cgroup a /proc/<pid>/cgroup names: the v2 unified line ("0::<path>") when present, else v1's systemd hierarchy, else the first
/// line's path.
pub fn parse_cgroup_path(content: &str) -> Option<String> {
    // By "hierarchy:controllers", the first of each.
    let mut paths: IndexMap<&str, &str> = IndexMap::new();
    for line in content.split('\n') {
        let Some(second) = line.find(':').and_then(|first| Some(first + 1 + line[first + 1..].find(':')?)) else {
            continue;
        };
        paths.entry(&line[..second]).or_insert_with(|| str16::trim(&line[second + 1..]));
    }
    let systemd = || paths.iter().find(|(key, _)| key.ends_with(":name=systemd")).map(|(_, path)| path);
    let path = paths.get("0:").or_else(systemd).or_else(|| paths.values().next())?;
    (!path.is_empty()).then(|| (*path).to_owned())
}

/// Per-second rate (whole) of a cumulative counter, or `None` when unusable (reset, no time passed).
pub fn rate_per_second(previous: i64, current: i64, elapsed_ms: f64) -> Option<f64> {
    if elapsed_ms <= 0.0 || current < previous {
        return None;
    }
    Some(rt::num::round((current - previous) as f64 / elapsed_ms * 1000.0))
}

/// A process's share of the whole host's CPU between two scans: its own tick delta over the delta of /proc/stat's aggregate line (which
/// sums every core), so every core busy is 100. One decimal; `None` when either delta is unusable.
pub fn process_cpu_percent(previous_ticks: i64, current_ticks: i64, total_delta: i64) -> Option<f64> {
    if total_delta <= 0 || current_ticks < previous_ticks {
        return None;
    }
    let percent = (current_ticks - previous_ticks) as f64 / total_delta as f64 * 100.0;
    Some(rt::num::round(percent.min(100.0) * 10.0) / 10.0)
}

/// NUL-separated /proc/<pid>/cmdline → a display string (empty for kernel threads).
pub fn parse_cmdline(content: &str) -> String {
    let argv: Vec<&str> = content.split('\0').filter(|arg| !arg.is_empty()).collect();
    str16::trim(&argv.join(" ")).to_owned()
}

/// RFC 5952 text for 16 raw address bytes (longest zero run collapsed to "::").
fn format_ipv6(bytes: &[u8]) -> String {
    let groups: Vec<u16> = bytes.chunks_exact(2).map(|pair| pair.iter().fold(0, |group, byte| group << 8 | u16::from(*byte))).collect();
    let (mut best_start, mut best_length) = (0, 0);
    let mut run_length = 0;
    for (index, group) in groups.iter().enumerate() {
        run_length = if *group == 0 { run_length + 1 } else { 0 };
        if run_length > best_length {
            (best_start, best_length) = (index + 1 - run_length, run_length);
        }
    }
    let hex = |groups: &[u16]| groups.iter().map(|group| format!("{group:x}")).collect::<Vec<_>>().join(":");
    if best_length < 2 {
        return hex(&groups);
    }
    format!("{}::{}", hex(&groups[..best_start]), hex(&groups[best_start + best_length..]))
}

/// Decode a `local_address` cell of /proc/net/tcp[6] ("<hex addr>:<hex port>"). The address is a sequence of 32-bit words in HOST byte
/// order, so on a little-endian host each 4-byte word is reversed: "0100007F" is 127.0.0.1.
pub fn decode_proc_net_address(value: &str, ipv6: bool) -> Option<ProcNetAddress> {
    let (raw_address, raw_port) = value.rsplit_once(':')?;
    let hex = re!(r"^[0-9A-Fa-f]+$");
    if !hex.test(raw_port) {
        return None;
    }
    let port = rt::num::parse_int(raw_port, 16) as i64;
    let expected = if ipv6 { 32 } else { 8 };
    if raw_address.len() != expected || !hex.test(raw_address) {
        return None;
    }
    let mut bytes: Vec<u8> = Vec::new();
    for word in 0..expected / 8 {
        let raw = u32::from_str_radix(&raw_address[word * 8..][..8], 16).ok()?;
        bytes.extend(raw.to_le_bytes());
    }
    let address = if ipv6 { format_ipv6(&bytes) } else { bytes.iter().map(u8::to_string).collect::<Vec<_>>().join(".") };
    Some(ProcNetAddress { address, port })
}

/// LISTEN (state `0A`) rows of a /proc/net/tcp[6] dump.
pub fn parse_proc_net_tcp(content: &str, ipv6: bool) -> Vec<ListeningSocket> {
    let mut rows = Vec::new();
    for line in content.split('\n').skip(1) {
        let fields = words(line);
        if fields.get(3) != Some(&"0A") {
            continue;
        }
        let decoded = decode_proc_net_address(fields.get(1).unwrap_or(&""), ipv6);
        if let (Some(ProcNetAddress { address, port }), Some(inode)) = (decoded, integer(number(&fields, 9))) {
            rows.push(ListeningSocket { address, port, inode });
        }
    }
    rows
}

/// Inode of a `socket:[N]` /proc/<pid>/fd symlink target, or `None`.
pub fn parse_socket_inode(target: &str) -> Option<i64> {
    let found = re!(r"^socket:\[(\d+)\]$").exec(target)?;
    integer(rt::num::number(found.str(1)))
}

/// Every pid reachable downward from `roots`, breadth-first, with the session it belongs to (inherited from the nearest ancestor root that
/// names one). A visited set plus the depth cap make a corrupted parent chain terminate instead of looping.
pub fn collect_tree<P: HasParent>(procs: &IndexMap<i64, P>, roots: &SessionTree) -> SessionTree {
    let mut children: HashMap<i64, Vec<i64>> = HashMap::new();
    for (pid, proc) in procs {
        children.entry(proc.ppid()).or_default().push(*pid);
    }
    let mut tree = SessionTree::new();
    let mut queue = VecDeque::new();
    for (pid, session_id) in roots {
        if procs.contains_key(pid) && !tree.contains_key(pid) {
            tree.insert(*pid, session_id.clone());
            queue.push_back((*pid, session_id.clone(), 0));
        }
    }
    while let Some((pid, session_id, depth)) = queue.pop_front() {
        if depth >= MAX_DEPTH {
            continue;
        }
        for child in children.get(&pid).into_iter().flatten() {
            if tree.contains_key(child) {
                continue;
            }
            let session_id = roots.get(child).cloned().flatten().or_else(|| session_id.clone());
            tree.insert(*child, session_id.clone());
            queue.push_back((*child, session_id, depth + 1));
        }
    }
    tree
}

/// True if `pid` is one of `roots` or descends from one. Walks ANCESTORS (one hop per level) with the depth cap as the cycle guard: the
/// boundary the kill route enforces before signalling anything.
pub fn descends_from_root<P: HasParent>(procs: &IndexMap<i64, P>, roots: &IndexSet<i64>, pid: i64) -> bool {
    let mut current = pid;
    for _ in 0..=MAX_DEPTH {
        if roots.contains(&current) {
            return true;
        }
        match procs.get(&current).map(HasParent::ppid) {
            Some(ppid) if ppid > 0 && ppid != current => current = ppid,
            _ => return false,
        }
    }
    false
}

/// `guarded` plus every process each of them runs under, init excepted: signalling an ancestor of the daemon (the desktop app, a dev shell)
/// or of the tmux server takes what is below it down with it, so none is a target.
pub fn shielded_pids<P: HasParent>(procs: &IndexMap<i64, P>, guarded: impl IntoIterator<Item = i64>) -> IndexSet<i64> {
    let mut shielded = IndexSet::new();
    for pid in guarded {
        let mut current = pid;
        for _ in 0..=MAX_DEPTH {
            if current <= 1 || !shielded.insert(current) {
                break;
            }
            match procs.get(&current).map(HasParent::ppid) {
                Some(ppid) if ppid != current => current = ppid,
                _ => break,
            }
        }
    }
    shielded
}

/// `pid` plus every pid currently under it, breadth-first (depth-capped, cycle-safe).
fn collect_descendants<P: HasParent>(procs: &IndexMap<i64, P>, pid: i64) -> Vec<i64> {
    collect_tree(procs, &IndexMap::from([(pid, None)])).into_keys().collect()
}

// Service

async fn read_text_file(path: &str) -> Option<String> {
    fs::read_file_to_string(path).await.ok()
}

/// `items.map(f)` with at most `limit` calls in flight; order is preserved.
async fn map_limited<T, R, F: Future<Output = R>>(items: Vec<T>, limit: usize, f: impl Fn(T) -> F) -> Vec<R> {
    let results: RefCell<Vec<Option<R>>> = RefCell::new(items.iter().map(|_| None).collect());
    let workers = limit.min(items.len());
    let next = RefCell::new(items.into_iter().enumerate());
    let worker = || async {
        loop {
            let Some((index, item)) = next.borrow_mut().next() else {
                return;
            };
            let result = f(item).await;
            if let Some(slot) = results.borrow_mut().get_mut(index) {
                *slot = Some(result);
            }
        }
    };
    let mut running: FuturesUnordered<_> = (0..workers).map(|_| worker()).collect();
    while running.next().await.is_some() {}
    drop(running);
    results.into_inner().into_iter().flatten().collect()
}

/// `total` and `free` in bytes → the used share, in whole percent.
fn used_percent(total: i64, free: i64) -> f64 {
    if total <= 0 {
        return 0.0;
    }
    rt::num::round((total - free) as f64 / total as f64 * 100.0)
}

fn unsupported_resources(path: &str) -> SystemResourcesResponse {
    SystemResourcesResponse {
        supported: false,
        // Zeroed, not the real core count: nothing here was measured, and a half-real payload invites a client to render it as if it were.
        cpu: SystemCpuLoad { percent: 0.0, cores: 0 },
        memory: SystemMemory { total_bytes: 0, available_bytes: 0, used_percent: 0.0 },
        workspaces_disk: SystemWorkspacesDisk { total_bytes: None, free_bytes: None, used_percent: None, path: path.to_owned() },
        ..Default::default()
    }
}

/// Epoch milliseconds of a process start, from the boot time in seconds and its ticks after boot.
fn started_at(boot_time: i64, starttime: i64) -> i64 {
    rt::num::round_i64((boot_time as f64 + starttime as f64 / USER_HZ as f64) * 1000.0)
}

/// ppid + starttime of a live pid, or `None` when it is gone or unreadable.
pub async fn read_proc_identity(pid: i64) -> Option<ProcIdentity> {
    parse_proc_stat(&read_text_file(&format!("/proc/{pid}/stat")).await?)
}

/// Confirm a pid is still the process the /proc snapshot saw, and hand back its starttime as a stable handle on that identity.
///
/// Between the snapshot and the signal a target can exit and the kernel can hand its pid to an unrelated process. The parent is what the
/// snapshot recorded, so it is what proves the pid was not recycled; but ppid is NOT usable once signalling starts (a parent that exits
/// reparents its children), which is why the caller switches to starttime for the final check before each signal.
pub async fn verify_process_identity(pid: i64, expected_ppid: i64) -> Option<i64> {
    read_proc_identity(pid).await.filter(|identity| identity.ppid == expected_ppid).map(|identity| identity.starttime)
}

/// One reading of every cumulative host counter the resource rates derive from, taken together so CPU, network and disk all describe the
/// same interval.
#[derive(Clone, Copy, Debug)]
struct HostCounters {
    /// Monotonic milliseconds.
    at: f64,
    cpu: Option<CpuSample>,
    net: Option<NetCounters>,
    disk: Option<ProcIo>,
}

impl HostCounters {
    fn parse(at: f64, stat: Option<String>, net_dev: Option<String>, disk_stats: Option<String>) -> Self {
        Self {
            at,
            cpu: stat.and_then(|stat| parse_cpu_sample(&stat)),
            net: net_dev.and_then(|net_dev| parse_net_dev(&net_dev)),
            disk: disk_stats.and_then(|disk_stats| parse_disk_stats(&disk_stats)),
        }
    }

    fn read_sync() -> Self {
        let read = |path| fs::sync::read_file_to_string(path).ok();
        let at = monotonic_ms();
        Self::parse(at, read("/proc/stat"), read("/proc/net/dev"), read("/proc/diskstats"))
    }

    async fn read() -> Self {
        let (stat, net_dev, disk_stats) =
            futures::join!(read_text_file("/proc/stat"), read_text_file("/proc/net/dev"), read_text_file("/proc/diskstats"));
        Self::parse(monotonic_ms(), stat, net_dev, disk_stats)
    }
}

/// Both directions of a counter pair as rates, or `None` if either is unusable.
fn rate_pair(previous: Option<(i64, i64)>, current: Option<(i64, i64)>, elapsed_ms: f64) -> Option<(f64, f64)> {
    let (previous, current) = (previous?, current?);
    Some((rate_per_second(previous.0, current.0, elapsed_ms)?, rate_per_second(previous.1, current.1, elapsed_ms)?))
}

fn io_pair(io: Option<ProcIo>) -> Option<(i64, i64)> {
    io.map(|io| (io.read_bytes, io.write_bytes))
}

/// Host identity for the status footer.
fn host_info() -> SystemHostInfo {
    // No passwd entry for this uid (a bare container): leave the user blank.
    let user = os::user_info().map(|user| user.username).unwrap_or_default();
    SystemHostInfo { hostname: os::hostname(), kernel: os::release(), arch: os::arch().to_owned(), user }
}

/// What one process scan measured for a pid, against the scan before it.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ProcMetrics {
    pub cpu_percent: Option<f64>,
    pub disk_read_bps: Option<f64>,
    pub disk_write_bps: Option<f64>,
}

/// The ticks of a [`ProcReading`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ProcTicks {
    pub starttime: i64,
    pub cpu_ticks: i64,
}

/// What [`proc_metrics`] reads of one process.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ProcReading {
    /// Without it there is nothing to measure.
    pub stat: Option<ProcTicks>,
    pub io: Option<ProcIo>,
}

/// The counters a scan keeps per pid so the next scan can take a delta.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProcSample {
    /// Identity: a recycled pid has a different starttime and must not be diffed.
    pub starttime: i64,
    pub cpu_ticks: i64,
    pub io: Option<ProcIo>,
}

/// One scan's counters.
#[derive(Clone, Debug, PartialEq)]
pub struct ProcSamples {
    /// Monotonic milliseconds: a wall-clock step must not stall the rates.
    pub at: f64,
    /// /proc/stat's aggregate tick total at the scan.
    pub total_ticks: i64,
    pub by_pid: IndexMap<i64, ProcSample>,
}

/// [`proc_metrics`]'s answer.
#[derive(Clone, Debug)]
pub struct ProcMetricsScan {
    pub metrics: IndexMap<i64, ProcMetrics>,
    /// The baseline for the next scan: the previous one is kept until a scan is far enough past it to replace it.
    pub samples: Option<Rc<ProcSamples>>,
}

/// Per-pid CPU share and disk rates of `procs` against `previous`. A pid absent from the previous scan, recycled since (different
/// starttime), or diffed over a gap outside [`MIN_SAMPLE_INTERVAL_MS`, `CPU_STALE_INTERVAL_MS`] measures `None`: a number averaged over an
/// idle hour is not "now", and one over a few milliseconds is noise.
pub fn proc_metrics(procs: &IndexMap<i64, ProcReading>, previous: Option<Rc<ProcSamples>>, at: f64, total_ticks: Option<i64>) -> ProcMetricsScan {
    let mut metrics = IndexMap::new();
    let gap = previous.as_ref().map_or(0.0, |previous| at - previous.at);
    // The previous scan, when the gap to it makes a rate, with /proc/stat's tick delta.
    let usable = previous
        .as_ref()
        .zip(total_ticks)
        .filter(|_| gap >= MIN_SAMPLE_INTERVAL_MS as f64 && gap <= CPU_STALE_INTERVAL_MS as f64)
        .map(|(previous, total_ticks)| (previous, total_ticks - previous.total_ticks));
    let mut by_pid = IndexMap::new();
    for (pid, proc) in procs {
        let Some(stat) = proc.stat else {
            continue;
        };
        let sample = ProcSample { starttime: stat.starttime, cpu_ticks: stat.cpu_ticks, io: proc.io };
        by_pid.insert(*pid, sample);
        let before = usable.and_then(|(previous, total_delta)| Some((previous.by_pid.get(pid)?, total_delta)));
        let Some((before, total_delta)) = before.filter(|(before, _)| before.starttime == sample.starttime) else {
            metrics.insert(*pid, ProcMetrics::default());
            continue;
        };
        let io = rate_pair(io_pair(before.io), io_pair(sample.io), gap);
        metrics.insert(
            *pid,
            ProcMetrics {
                cpu_percent: process_cpu_percent(before.cpu_ticks, sample.cpu_ticks, total_delta),
                disk_read_bps: io.map(|io| io.0),
                disk_write_bps: io.map(|io| io.1),
            },
        );
    }
    // Replace the baseline only once this scan is far enough past it (or past staleness): a scan that finished right after another must not
    // become the next one's baseline.
    let samples = match total_ticks {
        Some(total_ticks) if previous.is_none() || gap >= MIN_SAMPLE_INTERVAL_MS as f64 => Some(Rc::new(ProcSamples { at, total_ticks, by_pid })),
        _ => previous,
    };
    ProcMetricsScan { metrics, samples }
}

/// The /proc process scan plus the tree derived from it, cached for a beat.
struct TreeSnapshot {
    at: i64,
    procs: IndexMap<i64, ProcSnapshot>,
    roots: SessionTree,
    tree: SessionTree,
    metrics: IndexMap<i64, ProcMetrics>,
    tmux_server_pid: Option<i64>,
}

/// What came of [`SystemStatusService::kill`]. TS: `{ ok, … }`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum KillResult {
    /// `ok: true`: how many processes got the signal.
    Killed { killed: i64, signal: KillProcessSignal },
    /// `ok: false`.
    Refused { code: KillProcessErrorCode, error: String },
}
impl KillResult {
    /// TS `result.ok`.
    pub fn is_ok(&self) -> bool {
        matches!(self, Self::Killed { .. })
    }
}

/// uid → name.
type Users = Rc<IndexMap<i64, String>>;

fn refused(code: KillProcessErrorCode, error: impl Into<String>) -> KillResult {
    KillResult::Refused { code, error: error.into() }
}

/// CPU share and network/disk rates since the previous read.
struct HostRates {
    cpu_percent: f64,
    network: Option<SystemNetworkRates>,
    disk_io: Option<SystemDiskIoRates>,
}

/// The host's status, read on demand behind short caches.
pub struct SystemStatusService {
    options: SystemStatusOptions,
    tmux: Tmux,
    counters: Cell<Option<HostCounters>>,
    last_cpu_percent: Cell<f64>,
    /// With the time it was taken.
    resources_cache: RefCell<Option<(i64, SystemResourcesResponse)>>,
    tree_cache: RefCell<Option<Rc<TreeSnapshot>>>,
    /// The /proc scan currently in flight, shared by concurrent cold callers.
    tree_scan: RefCell<Option<Promise<Rc<TreeSnapshot>>>>,
    /// Per-pid counters of the latest scan, the baseline of the next one's rates.
    proc_samples: RefCell<Option<Rc<ProcSamples>>>,
    /// uid → name, with the time it was read.
    passwd: RefCell<Option<(i64, Users)>>,
}
impl SystemStatusService {
    /// Seeds the host counters, so the first read has something to subtract from.
    pub fn new(options: SystemStatusOptions) -> Rc<Self> {
        Rc::new(Self {
            tmux: Tmux::new(options.tmux_socket.clone()),
            options,
            counters: Cell::new(SYSTEM_STATUS_SUPPORTED.then(HostCounters::read_sync)),
            last_cpu_percent: Cell::new(0.0),
            resources_cache: RefCell::default(),
            tree_cache: RefCell::default(),
            tree_scan: RefCell::default(),
            proc_samples: RefCell::default(),
            passwd: RefCell::default(),
        })
    }

    /// CPU, memory, disk and network. A volume that cannot be measured is `None`, never 0.
    pub async fn resources(&self) -> SystemResourcesResponse {
        if !SYSTEM_STATUS_SUPPORTED {
            return unsupported_resources(&(self.options.fs_root)());
        }
        let now = now_ms();
        if let Some((at, value)) = &*self.resources_cache.borrow()
            && now - at < RESOURCES_CACHE_MS
        {
            return value.clone();
        }
        let value = self.read_resources().await;
        self.resources_cache.replace(Some((now, value.clone())));
        value
    }

    /// With no background poller the stored baseline is as old as the last request: after an idle hour the first read would report the
    /// average over that hour, not the load right now. Past [`CPU_STALE_INTERVAL_MS`] it is discarded and a fresh pair of samples a few
    /// hundred ms apart is measured instead.
    async fn read_host_rates(&self) -> HostRates {
        let previous = self.counters.get();
        let mut current = HostCounters::read().await;
        let previous = match previous {
            Some(previous) if current.at - previous.at <= CPU_STALE_INTERVAL_MS as f64 => previous,
            _ => {
                rt::time::sleep(CPU_RESAMPLE_DELAY_MS).await;
                std::mem::replace(&mut current, HostCounters::read().await)
            }
        };
        self.counters.set(Some(current));

        if let Some(percent) = previous.cpu.zip(current.cpu).and_then(|(previous, current)| cpu_percent_from_samples(previous, current)) {
            self.last_cpu_percent.set(percent);
        }
        let elapsed_ms = current.at - previous.at;
        let net_pair = |net: Option<NetCounters>| net.map(|net| (net.rx_bytes, net.tx_bytes));
        let net = rate_pair(net_pair(previous.net), net_pair(current.net), elapsed_ms);
        let disk = rate_pair(io_pair(previous.disk), io_pair(current.disk), elapsed_ms);
        HostRates {
            cpu_percent: self.last_cpu_percent.get(),
            network: net.map(|(rx_bps, tx_bps)| SystemNetworkRates { rx_bps, tx_bps }),
            disk_io: disk.map(|(read_bps, write_bps)| SystemDiskIoRates { read_bps, write_bps }),
        }
    }

    async fn read_resources(&self) -> SystemResourcesResponse {
        let fs_root = (self.options.fs_root)();
        let (rates, mem_raw, disk) = futures::join!(self.read_host_rates(), read_text_file("/proc/meminfo"), fs::statfs(&fs_root));

        let memory = mem_raw.and_then(|raw| parse_mem_info(&raw)).unwrap_or_default();
        // bavail (not bfree) is the space an unprivileged process can actually use: bfree includes the root-reserved blocks. A failed statfs
        // reports "unknown", never 0/0%: an unmeasurable volume must not look like a full one.
        let disk = disk.ok().map(|disk| (disk.blocks.saturating_mul(disk.bsize), disk.bavail.saturating_mul(disk.bsize)));

        SystemResourcesResponse {
            supported: true,
            cpu: SystemCpuLoad { percent: rates.cpu_percent, cores: os::cpus().len() as i64 },
            memory: SystemMemory {
                total_bytes: memory.total_bytes,
                available_bytes: memory.available_bytes,
                used_percent: used_percent(memory.total_bytes, memory.available_bytes),
            },
            workspaces_disk: SystemWorkspacesDisk {
                total_bytes: disk.map(|(total, _)| total),
                free_bytes: disk.map(|(_, free)| free),
                used_percent: disk.map(|(total, free)| used_percent(total, free)),
                path: fs_root,
            },
            network: Some(rates.network),
            disk_io: Some(rates.disk_io),
            load_average: Some(os::loadavg()),
            uptime_seconds: Some(rt::num::round_i64(os::uptime())),
            host: Some(host_info()),
        }
    }

    /// uid → user name, re-read from /etc/passwd every few minutes.
    async fn users(&self) -> Users {
        let now = now_ms();
        if let Some((at, users)) = &*self.passwd.borrow()
            && now - at < PASSWD_CACHE_MS
        {
            return users.clone();
        }
        let users = Rc::new(read_text_file("/etc/passwd").await.map(|raw| parse_passwd(&raw)).unwrap_or_default());
        self.passwd.replace(Some((now, users.clone())));
        users
    }

    /// `Tree` (what a client that predates whole-host listing renders, and the route's default) lists the daemon's own tree only; `Host`
    /// lists every user-space process with `managed` marking ours.
    pub async fn processes(self: &Rc<Self>, scope: SystemProcessesScope) -> SystemProcessesResponse {
        if !SYSTEM_STATUS_SUPPORTED {
            return SystemProcessesResponse { supported: false, daemon_pid: process::pid(), processes: Vec::new() };
        }
        let (snapshot, users, boot_time) = futures::join!(self.snapshot(false), self.users(), read_boot_time());
        let mut roles = IndexMap::from([(process::pid(), SystemProcessRole::Daemon)]);
        if let Some(pid) = snapshot.tmux_server_pid {
            roles.insert(pid, SystemProcessRole::Tmux);
        }
        for entry in self.protected_pid_entries().into_values() {
            if let Some(role) = entry.role {
                roles.insert(entry.pid, role);
            }
        }

        let shielded = shielded_pids(&snapshot.procs, roles.keys().copied());
        let uid = process::getuid();

        let mut processes = Vec::new();
        for (&pid, proc) in &snapshot.procs {
            let managed = snapshot.tree.contains_key(&pid);
            if proc.stat.is_some_and(|stat| stat.kernel_thread) || (scope == SystemProcessesScope::Tree && !managed) {
                continue;
            }
            let measured = snapshot.metrics.get(&pid).copied().unwrap_or_default();
            processes.push(SystemProcessInfo {
                pid,
                ppid: proc.ppid,
                name: proc.name.clone(),
                // Processes that scrubbed their argv have no cmdline; the comm name is the only thing left to show.
                cmdline: if proc.cmdline.is_empty() { proc.name.clone() } else { proc.cmdline.clone() },
                rss_bytes: proc.rss_bytes,
                session_id: snapshot.tree.get(&pid).cloned().flatten().filter(|id| !id.is_empty()),
                managed: Some(managed),
                stoppable: Some(pid > 1 && !shielded.contains(&pid) && (managed || proc.uid == Some(uid))),
                role: roles.get(&pid).cloned(),
                cpu_percent: Some(measured.cpu_percent),
                state: proc.stat.map(|stat| stat.state),
                threads: proc.stat.map(|stat| stat.threads),
                user: proc.uid.map(|uid| users.get(&uid).cloned().unwrap_or_else(|| uid.to_string())),
                started_at: proc.stat.zip(boot_time).map(|(stat, boot_time)| started_at(boot_time, stat.starttime)),
                disk_read_bps: Some(measured.disk_read_bps),
                disk_write_bps: Some(measured.disk_write_bps),
            });
        }
        processes.sort_by_key(|row| row.pid);
        SystemProcessesResponse { supported: true, daemon_pid: process::pid(), processes }
    }

    /// What one process' expanded row adds to its listing. `None` for a number that cannot name a process (`Number(…)` of the request's
    /// text, NaN included). Each read is independent: a process owned by another user still reports its start and cgroup.
    pub async fn process_details(&self, pid: f64) -> Option<SystemProcessDetailsResponse> {
        let pid = integer(pid).filter(|pid| *pid > 0)?;
        let empty = SystemProcessDetailsResponse { pid, ..Default::default() };
        if !SYSTEM_STATUS_SUPPORTED {
            return Some(empty);
        }
        let path = |entry: &str| format!("/proc/{pid}/{entry}");
        let (exe, cwd, fd, cgroup) = (path("exe"), path("cwd"), path("fd"), path("cgroup"));
        let (identity, boot_time, exe, cwd, fds, cgroup) =
            futures::join!(read_proc_identity(pid), read_boot_time(), fs::readlink(&exe), fs::readlink(&cwd), fs::readdir(&fd), read_text_file(&cgroup));
        let Some(identity) = identity else {
            return Some(SystemProcessDetailsResponse { supported: true, ..empty });
        };
        Some(SystemProcessDetailsResponse {
            supported: true,
            found: true,
            pid,
            started_at: boot_time.map(|boot_time| started_at(boot_time, identity.starttime)),
            exe: exe.ok(),
            cwd: cwd.ok(),
            open_files: fds.ok().map(|fds| fds.len() as i64),
            cgroup: cgroup.and_then(|cgroup| parse_cgroup_path(&cgroup)),
        })
    }

    /// The `protected_pids` supplier by pid, read fresh each time; a failing supplier yields nothing (it must not turn a kill into a 500).
    fn protected_pid_entries(&self) -> IndexMap<i64, ProtectedPid> {
        let entries = self.options.protected_pids.as_ref().and_then(|supplier| supplier().ok()).unwrap_or_default();
        entries.into_iter().map(|entry| (entry.pid, entry)).collect()
    }

    /// Signal `pid` (as in [`Self::process_details`]) and everything under it: SIGTERM when `signal` is `None`, else the string "SIGTERM" or
    /// "SIGKILL"; any other value is refused. Refused unless `pid` is inside this daemon's own tree or runs as the daemon's own user, and
    /// refused outright for the daemon itself, every process it runs under, the tmux server (the session-persistence layer) and anything
    /// the host reports via `protected_pids`. Refused too when the system let no signal through because every process left runs as another
    /// user.
    pub async fn kill(self: &Rc<Self>, pid: f64, signal: Option<&Value>) -> KillResult {
        if !SYSTEM_STATUS_SUPPORTED {
            return refused(KillProcessErrorCode::UnsupportedPlatform, "Process management is only available on Linux.");
        }
        let signal = match signal.map(Value::as_str) {
            None | Some(Some("SIGTERM")) => KillProcessSignal::Sigterm,
            Some(Some("SIGKILL")) => KillProcessSignal::Sigkill,
            _ => return refused(KillProcessErrorCode::InvalidSignal, "Signal must be SIGTERM or SIGKILL."),
        };
        let Some(pid) = integer(pid).filter(|pid| *pid > 1) else {
            return refused(KillProcessErrorCode::InvalidPid, "Invalid pid.");
        };
        if pid == process::pid() {
            return refused(KillProcessErrorCode::ProcessProtected, "Cannot stop the Orquester daemon itself.");
        }
        let server_pid = self.tmux.server_pid().await;
        if server_pid == Some(pid) {
            return refused(KillProcessErrorCode::ProcessProtected, "Cannot stop the tmux server that keeps sessions alive.");
        }
        // Daemon-owned infrastructure the host names: today the agent host, a plain daemon child when tmux is absent and an extra tree root
        // under tmux. Name what was refused by its label.
        let protected_pids = self.protected_pid_entries();
        if let Some(entry) = protected_pids.get(&pid) {
            return refused(KillProcessErrorCode::ProcessProtected, format!("Cannot stop {}.", entry.label));
        }

        // Never guard a kill on the shared cache: a snapshot up to SNAPSHOT_CACHE_MS old is exactly the window in which a pid can already have
        // been recycled.
        let snapshot = self.snapshot(true).await;
        let procs = &snapshot.procs;
        let guarded = [process::pid()].into_iter().chain(protected_pids.keys().copied()).chain(server_pid);
        let shielded = shielded_pids(procs, guarded);
        if shielded.contains(&pid) {
            let error = "Cannot stop a process the Orquester daemon, tmux server or agent host runs under.";
            return refused(KillProcessErrorCode::ProcessProtected, error);
        }
        // Ours by tree, or by uid: the daemon's user may signal its own processes from any terminal tab, so a container build or a stray
        // `nohup` is no less theirs for having started outside the tree.
        let own_user = procs.get(&pid).is_some_and(|proc| proc.uid == Some(process::getuid()));
        if !own_user && !descends_from_root(procs, &snapshot.roots.keys().copied().collect(), pid) {
            return refused(KillProcessErrorCode::ProcessNotManaged, "Process is neither managed by this daemon nor run as its user.");
        }

        // Two passes, because a pid can be recycled between the snapshot and the signal and a stranger must never get one. Pass one confirms
        // every target is still the process the snapshot saw (its parent is unchanged) and records its starttime; pass two re-checks that
        // starttime immediately before signalling. Once the first signal lands, parents start exiting and their children reparent, so ppid
        // stops being a usable identity, but starttime, captured while the tree was still intact, never changes. Deepest-first
        // (collect_descendants is breadth-first, hence the reverse), so children get their signal before the parent that would orphan them.
        let mut targets = Vec::new();
        for target in collect_descendants(procs, pid).into_iter().rev() {
            // Same exclusions as for the direct target: killing a subtree must not sweep up the daemon, the tmux server or the protected
            // infrastructure that happens to hang below the pid the user picked.
            if shielded.contains(&target) {
                continue;
            }
            let Some(proc) = procs.get(&target) else {
                continue;
            };
            if let Some(starttime) = verify_process_identity(target, proc.ppid).await {
                targets.push((target, starttime));
            }
        }

        let (mut killed, mut denied) = (0, false);
        for (target, starttime) in targets {
            if read_proc_identity(target).await.is_none_or(|identity| identity.starttime != starttime) {
                continue;
            }
            match process::kill(target, if signal == KillProcessSignal::Sigkill { process::SIGKILL } else { process::SIGTERM }) {
                Ok(()) => killed += 1,
                // Best-effort: already gone (ESRCH) or another user's (EPERM).
                Err(error) => denied |= error.code() == Some("EPERM"),
            }
        }
        // The tree just changed; don't let a poll a moment later show the corpses.
        self.tree_cache.replace(None);
        // Our tree can hold another user's process (a `sudo` in a terminal tab).
        if killed == 0 && denied {
            let error = "Process runs as another user, so the daemon is not allowed to signal it.";
            return refused(KillProcessErrorCode::ProcessNotManaged, error);
        }
        KillResult::Killed { killed, signal }
    }

    /// The TCP ports our processes listen on, by port, then pid, then address.
    pub async fn ports(self: &Rc<Self>) -> SystemPortsResponse {
        if !SYSTEM_STATUS_SUPPORTED {
            return SystemPortsResponse { supported: false, ports: Vec::new() };
        }
        let (tcp4, tcp6) = futures::join!(read_text_file("/proc/net/tcp"), read_text_file("/proc/net/tcp6"));
        let mut listening = parse_proc_net_tcp(&tcp4.unwrap_or_default(), false);
        listening.extend(parse_proc_net_tcp(&tcp6.unwrap_or_default(), true));
        if listening.is_empty() {
            return SystemPortsResponse { supported: true, ports: Vec::new() };
        }

        let snapshot = self.snapshot(false).await;
        // Only our own pids are scanned for socket fds: it keeps the readlink storm proportional to our tree (not the whole box) and avoids
        // EACCES noise from other users' /proc/<pid>/fd.
        let wanted = listening.iter().map(|row| row.inode).collect();
        let owners = socket_owners(&snapshot.tree, &snapshot.procs, &wanted).await;

        let mut ports = Vec::new();
        for ListeningSocket { address, port, inode } in listening {
            let Some(owner) = owners.get(&inode) else {
                continue;
            };
            ports.push(SystemPortInfo {
                port,
                address,
                pid: owner.pid,
                process_name: owner.process_name.clone(),
                session_id: owner.session_id.clone().filter(|id| !id.is_empty()),
            });
        }
        rt::sort::sort_by(&mut ports, |left, right| {
            left.port.cmp(&right.port).then(left.pid.cmp(&right.pid)).then_with(|| rt::intl::locale_compare(&left.address, &right.address))
        });
        SystemPortsResponse { supported: true, ports }
    }

    /// The /proc scan + our tree, shared between `processes()` and `ports()` (a status panel polls both, and each is a full scan of every
    /// pid on the box). `fresh` forces a re-scan: the kill guard must never decide on stale data.
    async fn snapshot(self: &Rc<Self>, fresh: bool) -> Rc<TreeSnapshot> {
        let now = now_ms();
        if !fresh {
            let cached = self.tree_cache.borrow().clone();
            if let Some(cached) = cached.filter(|cached| now - cached.at < SNAPSHOT_CACHE_MS) {
                return cached;
            }
            // The cache only helps SEQUENTIAL callers: on a cold cache two concurrent ones would each run a full /proc walk before either
            // could store its result, so they share the scan in flight. A `fresh` caller gets its own, but publishes it too: a concurrent
            // cold read can ride along with a scan that is by definition newer than the cache.
            let pending = self.tree_scan.borrow().clone();
            if let Some(pending) = pending {
                return pending.await;
            }
        }
        let this = self.clone();
        let scan = rt::spawn(async move { this.scan_tree(now).await });
        self.tree_scan.replace(Some(scan.clone()));
        let this = self.clone();
        // Spawned, so a caller that goes away does not leave a finished scan published.
        rt::spawn(async move {
            let value = scan.clone().await;
            let mut published = this.tree_scan.borrow_mut();
            if published.as_ref().is_some_and(|published| published.ptr_eq(&scan)) {
                *published = None;
            }
            value
        })
        .await
    }

    async fn scan_tree(&self, now: i64) -> Rc<TreeSnapshot> {
        let known = (self.options.list_session_ids)();
        let (procs, mut roots, stat_raw, tmux_server_pid) =
            futures::join!(snapshot_procs(), self.root_pids(&known), read_text_file("/proc/stat"), self.tmux.server_pid());
        // Whatever a provider CLI left behind is ours too, though no root leads to it any more: an orphan is found by the launch marker it
        // inherited.
        let orphans = launched_orphans(&procs, &collect_tree(&procs, &roots), &known).await;
        roots.extend(orphans);
        // Rates are diffed against the previous scan. Two scans can overlap (the kill guard's fresh one beside a poll); `proc_metrics` diffs
        // only over a gap of at least MIN_SAMPLE_INTERVAL_MS, so the second of two scans that land together measures nothing, never garbage.
        let total_ticks = stat_raw.and_then(|raw| parse_cpu_sample(&raw)).map(|sample| sample.total);
        let readings = procs.iter().map(|(pid, proc)| {
            let stat = proc.stat.map(|stat| ProcTicks { starttime: stat.starttime, cpu_ticks: stat.cpu_ticks });
            (*pid, ProcReading { stat, io: proc.io })
        });
        let ProcMetricsScan { metrics, samples } = proc_metrics(&readings.collect(), self.proc_samples.take(), monotonic_ms(), total_ticks);
        self.proc_samples.replace(samples);
        let tree = collect_tree(&procs, &roots);
        let value = Rc::new(TreeSnapshot { at: now, procs, roots, tree, metrics, tmux_server_pid });
        self.tree_cache.replace(Some(value.clone()));
        value
    }

    /// The pids to descend from: this daemon (its direct children are the attach PTYs and, on the no-tmux backend, the session PTYs
    /// themselves) plus every tmux session pane. With the tmux backend a session's command lives in the tmux server's process tree, NOT the
    /// daemon's, so without the pane pids the scan would miss every terminal. Service sessions (`orqsvc-`, e.g. the agent host) are left out:
    /// they are not user sessions and must not become kill targets (the host re-enters as an `extra_root_pids` root).
    async fn root_pids(&self, known: &IndexSet<String>) -> SessionTree {
        let mut roots = SessionTree::from([(process::pid(), None)]);
        for (session_id, pids) in self.tmux.pane_pids().await {
            for pid in pids {
                roots.insert(pid, known.contains(&session_id).then(|| session_id.clone()));
            }
        }
        // Service-session infrastructure whose CHILDREN are legal targets even though its own pane is excluded from the scan: the agent host
        // and every provider child it spawns. The host pid itself is refused by `protected_pids`, which is checked before the tree.
        let extra = self.options.extra_root_pids.as_ref().and_then(|supplier| supplier().ok()).unwrap_or_default();
        for pid in extra.into_iter().filter(|pid| *pid > 0) {
            roots.entry(pid).or_insert(None);
        }
        roots
    }
}

async fn read_boot_time() -> Option<i64> {
    parse_boot_time(&read_text_file("/proc/stat").await?)
}

/// The orphans a provider CLI left behind, as extra roots: every process of ours OUTSIDE the tree whose parent is init, or gone, and whose
/// environment carries the agent host's launch marker ([`launch_marker_of`]), labelled with its chat when the daemon knows it. What an
/// orphan started comes with it as its descendant ([`collect_tree`]), never as a root of its own; and a marked process whose parent still
/// runs outside every root is that parent's. A gap by construction: an orphan a SUBREAPER adopted (`systemd --user` around the desktop app,
/// a container's non-pid-1 init) has a live parent that is not init, and is not rooted either.
///
/// The Grok CLI starts its background shells and MCP servers in sessions of their own, so they outlive it reparented to init; the host stops
/// its MCP servers at every session end but the work its agent started only when the user ends the session (a deploy must never kill running
/// work), so a dev server runs on here by design, and a host that crashed swept nothing. A parent chain is gone once a process is orphaned;
/// its environment is not. Only processes of this daemon's own uid are read, and only those no root already reaches.
async fn launched_orphans(procs: &IndexMap<i64, ProcSnapshot>, tree: &SessionTree, known: &IndexSet<String>) -> SessionTree {
    let uid = process::getuid();
    let orphaned = |proc: &&ProcSnapshot| proc.ppid == 1 || !procs.contains_key(&proc.ppid);
    let candidates = procs.values().filter(|proc| !tree.contains_key(&proc.pid) && proc.pid > 1 && proc.uid == Some(uid)).filter(orphaned);
    let markers = map_limited(candidates.map(|proc| proc.pid).collect(), PROC_READ_CONCURRENCY, |pid| async move {
        // latin1: an environment is bytes; the marker is ASCII and must not hide behind a value elsewhere that is not UTF-8.
        let environ = fs::read_file_encoded(&format!("/proc/{pid}/environ"), Encoding::Latin1).await.ok()?;
        Some((pid, launch_marker_of(&environ)?.session_id))
    });
    let markers = markers.await.into_iter().flatten();
    markers.map(|(pid, session_id)| (pid, session_id.filter(|id| known.contains(id)))).collect()
}

/// Every process on the host, by pid, with its stat detail and, for our own uid, its I/O counters. Vanished/unreadable entries are skipped.
async fn snapshot_procs() -> IndexMap<i64, ProcSnapshot> {
    let Ok(entries) = fs::readdir("/proc").await else {
        return IndexMap::new();
    };
    let pids = entries.iter().filter_map(|entry| integer(rt::num::number(entry))).filter(|pid| *pid > 0).collect();
    let own_uid = process::getuid();
    let rows = map_limited(pids, PROC_READ_CONCURRENCY, |pid| async move {
        let path = |entry: &str| format!("/proc/{pid}/{entry}");
        let (status, cmdline, stat) = (path("status"), path("cmdline"), path("stat"));
        let (status, cmdline, stat) = futures::join!(read_text_file(&status), read_text_file(&cmdline), read_text_file(&stat));
        let ProcStatus { name, ppid, rss_bytes, uid } = parse_proc_status(&status?)?;
        // The kernel shows /proc/<pid>/io to the owner only; asking for anyone else's is a guaranteed EACCES per pid per scan.
        let io = if uid == Some(own_uid) { read_text_file(&path("io")).await.and_then(|io| parse_proc_io(&io)) } else { None };
        let (cmdline, stat) = (parse_cmdline(&cmdline.unwrap_or_default()), stat.and_then(|stat| parse_proc_stat_detail(&stat)));
        Some((pid, ProcSnapshot { pid, ppid, name, cmdline, rss_bytes, uid, stat, io }))
    });
    rows.await.into_iter().flatten().collect()
}

/// Which process holds a listening socket.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SocketOwner {
    pub pid: i64,
    pub process_name: String,
    pub session_id: Option<String>,
}

/// A socket inode a process holds a descriptor of.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SocketLink {
    pub pid: i64,
    pub inode: i64,
}

/// Attribute each listening inode to exactly one holder. A listen socket can be shared by a whole prefork/cluster pool: pick the LOWEST
/// pid, usually the parent that opened it, and always the same answer for the same host state.
pub fn resolve_socket_owners(links: &[SocketLink], tree: &SessionTree, names: &IndexMap<i64, String>, wanted: &IndexSet<i64>) -> IndexMap<i64, SocketOwner> {
    let mut owners: IndexMap<i64, SocketOwner> = IndexMap::new();
    for SocketLink { pid, inode } in links {
        if !wanted.contains(inode) || owners.get(inode).is_some_and(|existing| existing.pid <= *pid) {
            continue;
        }
        let process_name = names.get(pid).cloned().unwrap_or_default();
        owners.insert(*inode, SocketOwner { pid: *pid, process_name, session_id: tree.get(pid).cloned().flatten() });
    }
    owners
}

/// inode → owning process, for the listening inodes held by pids in our tree.
async fn socket_owners(tree: &SessionTree, procs: &IndexMap<i64, ProcSnapshot>, wanted: &IndexSet<i64>) -> IndexMap<i64, SocketOwner> {
    let candidates = tree.keys().copied().filter(|pid| procs.contains_key(pid)).collect();
    let fd_lists = map_limited(candidates, PROC_READ_CONCURRENCY, |pid| async move {
        (pid, fs::readdir(&format!("/proc/{pid}/fd")).await.unwrap_or_default())
    });
    // Flattened before the readlink pass so the limiter bounds the TOTAL number of in-flight symlink reads, not the number per process.
    let fds = fd_lists.await.into_iter().flat_map(|(pid, fds)| fds.into_iter().map(move |fd| (pid, fd))).collect();
    let links = map_limited(fds, PROC_READ_CONCURRENCY, |(pid, fd)| async move {
        let target = fs::readlink(&format!("/proc/{pid}/fd/{fd}")).await.ok()?;
        Some(SocketLink { pid, inode: parse_socket_inode(&target)? })
    });
    let links: Vec<SocketLink> = links.await.into_iter().flatten().collect();
    let names = procs.iter().map(|(pid, proc)| (*pid, proc.name.clone())).collect();
    resolve_socket_owners(&links, tree, &names, wanted)
}

#[cfg(test)]
#[path = "system_status_test.rs"]
mod system_status_test;
