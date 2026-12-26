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
use indexmap::{IndexMap, IndexSet};
use orq_api_5::api_pkg::{
    KillProcessErrorCode, KillProcessSignal, SystemPortsResponse, SystemProcessDetailsResponse, SystemProcessRole, SystemProcessState,
    SystemProcessesResponse, SystemProcessesScope, SystemResourcesResponse,
};
use rt::json::Value;
use rt::{Promise, Result};
use std::cell::{Cell, RefCell};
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
    /// Volume to report disk usage for: the file-browser sandbox root.
    pub fs_root: String,
    /// Socket of the dedicated tmux server that owns session panes.
    pub tmux_socket: String,
    /// Ids of the sessions the daemon currently tracks (labels tree nodes).
    pub list_session_ids: Rc<dyn Fn() -> IndexSet<String>>,
    /// Extra pids `kill` must refuse, alongside the daemon and the tmux server: infrastructure that happens to sit in the daemon's own tree
    /// (today the agent host). Read at kill time (not construction): the set changes as things respawn.
    pub protected_pids: Option<Rc<dyn Fn() -> Result<Vec<ProtectedPid>>>>,
    /// Extra tree ROOTS to descend from, beyond this process and the `orq-*` tmux panes: today the agent host (chat design spec §3.1 "Kill
    /// guard"), whose service session `pane_pids()` deliberately excludes. The host pid itself stays in `protected_pids`; only its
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

/// Sum the aggregate `cpu ` line of /proc/stat. `idle` counts iowait too (procps' convention): a process blocked on I/O is not consuming
/// the CPU.
pub fn parse_cpu_sample(content: &str) -> Option<CpuSample> {
    todo!()
}

/// Busy share (whole percent) of the jiffies between two /proc/stat samples, or `None` if unusable.
pub fn cpu_percent_from_samples(previous: CpuSample, current: CpuSample) -> Option<f64> {
    todo!()
}

/// MemTotal + MemAvailable from /proc/meminfo, in bytes. MemAvailable (not MemFree) is what could actually be handed to a new process:
/// MemFree counts reclaimable page cache as used. Pre-3.14 kernels have no MemAvailable: MemFree there.
pub fn parse_mem_info(content: &str) -> Option<MemInfo> {
    todo!()
}

/// Name/PPid/VmRSS (and the real uid) from /proc/<pid>/status. Preferred over /proc/<pid>/stat: it carries the RSS in kB and needs none of
/// stat's "comm may contain spaces and parentheses" handling.
pub fn parse_proc_status(content: &str) -> Option<ProcStatus> {
    todo!()
}

/// The agent host's launch marker in a NUL-separated /proc/<pid>/environ (`ORQUESTER_AGENT_LAUNCH=<one value per provider launch>`, which
/// every process a provider CLI starts inherits) and the chat it was launched for (`ORQUESTER_SESSION_ID`). `None` without a non-empty
/// marker.
pub fn launch_marker_of(environ: &str) -> Option<LaunchMarker> {
    todo!()
}

/// ppid (field 4) and starttime (field 22) of /proc/<pid>/stat: the identity re-check the kill guard runs against its snapshot. Field 2
/// (`comm`) may itself contain spaces AND parentheses, so the split starts after its LAST ")".
pub fn parse_proc_stat(content: &str) -> Option<ProcIdentity> {
    todo!()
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
    todo!()
}

/// `read_bytes`/`write_bytes` of /proc/<pid>/io: bytes that actually reached the block layer, unlike `rchar`/`wchar`.
pub fn parse_proc_io(content: &str) -> Option<ProcIo> {
    todo!()
}

/// Interfaces whose traffic is not the host's own wire traffic: loopback, and container/VPN plumbing whose bytes ALSO cross the physical
/// interface (counting both would double them).
pub fn is_virtual_interface(name: &str) -> bool {
    todo!()
}

/// Summed rx/tx bytes of /proc/net/dev over every non-virtual interface.
pub fn parse_net_dev(content: &str) -> Option<NetCounters> {
    todo!()
}

/// Bytes read/written by whole disks in /proc/diskstats. Partitions and the device-mapper volumes stacked on a disk are skipped: their I/O
/// is the same I/O the disk below already counts. Sectors here are always 512 bytes.
pub fn parse_disk_stats(content: &str) -> Option<ProcIo> {
    todo!()
}

/// uid → name from /etc/passwd; malformed lines are skipped.
pub fn parse_passwd(content: &str) -> IndexMap<i64, String> {
    todo!()
}

/// The `btime` line of /proc/stat: boot time in epoch seconds.
pub fn parse_boot_time(content: &str) -> Option<i64> {
    todo!()
}

/// The cgroup a /proc/<pid>/cgroup names: the v2 unified line ("0::<path>") when present, else v1's systemd hierarchy, else the first
/// line's path.
pub fn parse_cgroup_path(content: &str) -> Option<String> {
    todo!()
}

/// Per-second rate (whole) of a cumulative counter, or `None` when unusable (reset, no time passed).
pub fn rate_per_second(previous: i64, current: i64, elapsed_ms: f64) -> Option<f64> {
    todo!()
}

/// A process's share of the whole host's CPU between two scans: its own tick delta over the delta of /proc/stat's aggregate line (which
/// sums every core), so every core busy is 100. One decimal; `None` when either delta is unusable.
pub fn process_cpu_percent(previous_ticks: i64, current_ticks: i64, total_delta: i64) -> Option<f64> {
    todo!()
}

/// NUL-separated /proc/<pid>/cmdline → a display string (empty for kernel threads).
pub fn parse_cmdline(content: &str) -> String {
    todo!()
}

/// Decode a `local_address` cell of /proc/net/tcp[6] ("<hex addr>:<hex port>"). The address is a sequence of 32-bit words in HOST byte
/// order, so on a little-endian host each 4-byte word is reversed: "0100007F" is 127.0.0.1.
pub fn decode_proc_net_address(value: &str, ipv6: bool) -> Option<ProcNetAddress> {
    todo!()
}

/// LISTEN (state `0A`) rows of a /proc/net/tcp[6] dump.
pub fn parse_proc_net_tcp(content: &str, ipv6: bool) -> Vec<ListeningSocket> {
    todo!()
}

/// Inode of a `socket:[N]` /proc/<pid>/fd symlink target, or `None`.
pub fn parse_socket_inode(target: &str) -> Option<i64> {
    todo!()
}

/// Every pid reachable downward from `roots`, breadth-first, with the session it belongs to (inherited from the nearest ancestor root that
/// names one). A visited set plus the depth cap make a corrupted parent chain terminate instead of looping.
pub fn collect_tree<P: HasParent>(procs: &IndexMap<i64, P>, roots: &SessionTree) -> SessionTree {
    todo!()
}

/// True if `pid` is one of `roots` or descends from one. Walks ANCESTORS (one hop per level) with the depth cap as the cycle guard: the
/// boundary the kill route enforces before signalling anything.
pub fn descends_from_root<P: HasParent>(procs: &IndexMap<i64, P>, roots: &IndexSet<i64>, pid: i64) -> bool {
    todo!()
}

/// `guarded` plus every process each of them runs under, init excepted: signalling an ancestor of the daemon (the desktop app, a dev shell)
/// or of the tmux server takes what is below it down with it, so none is a target.
pub fn shielded_pids<P: HasParent>(procs: &IndexMap<i64, P>, guarded: impl IntoIterator<Item = i64>) -> IndexSet<i64> {
    todo!()
}

/// ppid + starttime of a live pid, or `None` when it is gone or unreadable.
pub async fn read_proc_identity(pid: i64) -> Option<ProcIdentity> {
    todo!()
}

/// Confirm a pid is still the process the /proc snapshot saw, and hand back its starttime as a stable handle on that identity.
///
/// Between the snapshot and the signal a target can exit and the kernel can hand its pid to an unrelated process. The parent is what the
/// snapshot recorded, so it is what proves the pid was not recycled; but ppid is NOT usable once signalling starts (a parent that exits
/// reparents its children), which is why the caller switches to starttime for the final check before each signal.
pub async fn verify_process_identity(pid: i64, expected_ppid: i64) -> Option<i64> {
    todo!()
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
    todo!()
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
    passwd: RefCell<Option<(i64, Rc<IndexMap<i64, String>>)>>,
}
impl SystemStatusService {
    /// Seeds the host counters, so the first read has something to subtract from.
    pub fn new(options: SystemStatusOptions) -> Rc<Self> {
        todo!()
    }

    /// CPU, memory, disk and network. A volume that cannot be measured is `None`, never 0.
    pub async fn resources(&self) -> SystemResourcesResponse {
        todo!()
    }

    /// `Tree` (what a client that predates whole-host listing renders, and the route's default) lists the daemon's own tree only; `Host`
    /// lists every user-space process with `managed` marking ours.
    pub async fn processes(self: &Rc<Self>, scope: SystemProcessesScope) -> SystemProcessesResponse {
        todo!()
    }

    /// What one process' expanded row adds to its listing. `None` for a number that cannot name a process (`Number(…)` of the request's
    /// text, NaN included). Each read is independent: a process owned by another user still reports its start and cgroup.
    pub async fn process_details(&self, pid: f64) -> Option<SystemProcessDetailsResponse> {
        todo!()
    }

    /// Signal `pid` (as in [`Self::process_details`]) and everything under it: SIGTERM when `signal` is `None`, else the string "SIGTERM" or
    /// "SIGKILL"; any other value is refused. Refused unless `pid` is inside this daemon's own tree or runs as the daemon's own user, and
    /// refused outright for the daemon itself, every process it runs under, the tmux server (the session-persistence layer) and anything
    /// the host reports via `protected_pids`.
    pub async fn kill(self: &Rc<Self>, pid: f64, signal: Option<&Value>) -> KillResult {
        todo!()
    }

    /// The TCP ports our processes listen on, by port, then pid, then address.
    pub async fn ports(self: &Rc<Self>) -> SystemPortsResponse {
        todo!()
    }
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
    todo!()
}
