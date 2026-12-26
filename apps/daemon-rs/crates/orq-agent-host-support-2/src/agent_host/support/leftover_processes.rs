//! Port of apps/daemon/src/agent-host/support/leftover-processes.ts
//!
//! What a provider CLI leaves behind when it ends (spec §3.1 "A running state never outlives its process").
//!
//! `spawn.rs` puts every provider child at the head of its own process group and a stop signals the whole group. That is not
//! enough for Grok: its CLI starts every child in a SESSION of its own, its background shells and MCP servers alike (Grok
//! fixtures README observation 48), so whatever it started is reparented to init the moment it exits.
//!
//! **Which processes are the launch's.** Once a process is orphaned its parent chain is gone; two things are not. Its
//! environment: the host sets [`AGENT_LAUNCH_ENV_VAR`], one value per launch, which every descendant inherits. And its session:
//! each child of the CLI leads one, which everything that child starts stays in unless it daemonizes. The sessions are recorded
//! while the CLI lives ([`record_child_sessions`]), and a sweep takes only processes that carry the marker AND sit in a recorded
//! scope: a host-wide helper a chat happened to start first (agent-browser's daemon, an SSH ControlMaster) carries the marker
//! and is spared. A descendant that scrubbed its environment (`env -i`, `sudo`) escapes.
//!
//! **Never a recycled pid**: a process is identified by its `/proc` starttime, read on both sides of the environment read that
//! matched it and again immediately before each signal. A session id is a pid too: a session whose leader still lives must have
//! the leader that was recorded. A zombie is gone already.
//!
//! **A sweep's scope** ([`LeftoverScope`]): recorded SESSIONS (Grok); the CLI's own PROCESS GROUP ([`record_own_group`]), only
//! of a CLI that leads one, so nothing here can reach the host's group; recorded HELPER PROCESSES ([`record_helper_processes`]):
//! the CLI's children while its session opened, before any of the user's work ran, and their descendants that stayed in their
//! session.
//!
//! **The CLI's lifeline watcher is never taken** (`lifeline.rs`): a sweep that stopped it while the CLI still ran would leave
//! that CLI working after a host death. It ends by itself.
//!
//! **Shared daemons are never taken**, whichever scope would hold them: agent-browser's daemon and the Chromium it drives, which
//! mark themselves with `AGENT_BROWSER_DAEMON`, and a tmux server, by name. T3 Code (`apps/server/src/process/agentScope.ts`)
//! reaps an agent's whole systemd scope, those included; here the shared browser outlives the chat by design.
//!
//! WHICH scopes a sweep takes, and when, is the caller's policy (`GrokSession`, `ProviderLeftovers`): a deploy must never kill
//! running work. **Linux-only**: everything here reads `/proc`; elsewhere nothing is read or signalled.
use async_trait::async_trait;
use futures::future::join_all;
use indexmap::IndexMap;
use orq_agent_host_session_tools_1::agent_host::support::spawn::DEFAULT_KILL_GRACE_MS;
use orq_agent_host_support_1::agent_host::support::lifeline::is_lifeline_watcher;
use rt::process::{SIGKILL, SIGTERM, Signal};
use rt::time::{now_ms, sleep};
use rt::{Result, buffer, num};
use serde::{Deserialize, Serialize};
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::Rc;

/// The launch marker: `<name>=<one value per provider launch>`, set on the launch environment and inherited by every
/// descendant. Read by this module (a launch's own leftovers) and by the daemon's kill guard (any launch's).
pub const AGENT_LAUNCH_ENV_VAR: &str = "ORQUESTER_AGENT_LAUNCH";

/// How often the grace window checks whether everything is gone already.
const POLL_MS: i64 = 50;

/// At most this many `/proc` reads in flight, as the kill guard's scan.
const READ_CONCURRENCY: usize = 16;

/// The environment variables that mark a process as a host-wide daemon every chat shares. `AGENT_BROWSER_DAEMON`:
/// agent-browser's daemon (0.39 reads it at start-up to run as the daemon), inherited by the Chromium it launches.
const SHARED_DAEMON_ENV_VARS: [&str; 1] = ["AGENT_BROWSER_DAEMON"];

/// Whether a process is a shared daemon a sweep never takes: by its environment, or by its name (`comm`: a tmux server is the
/// user's terminal).
fn is_shared_daemon(environ: &str, comm: &str) -> bool {
    comm.starts_with("tmux")
        || environ.split('\0').any(|entry| SHARED_DAEMON_ENV_VARS.iter().any(|name| entry.strip_prefix(name).is_some_and(|rest| rest.starts_with('='))))
}

/// At most this many helper processes are recorded per launch: an MCP server's tree, not a build farm.
const MAX_HELPER_PROCESSES: usize = 256;

/// The variable every provider launch of a thread carries its thread id in (`env.rs`).
const SESSION_ID_ENV_VAR: &str = "ORQUESTER_SESSION_ID";

/// One process as `/proc/<pid>/stat` names it: its identity, its place, whether it still runs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProcStat {
    /// Field 22: invariant for the life of a process, the identity a pid alone is not.
    pub starttime: i64,
    /// Field 3: `Z` (zombie) and `X` (dead) are gone.
    pub state: String,
    /// Field 4.
    pub ppid: i64,
    /// Field 5: the process group, the pid of the process that leads it.
    pub pgid: i64,
    /// Field 6: the session, the pid of the process that leads it.
    pub sid: i64,
    /// Field 2, without its parentheses: the executable's name, at most 15 bytes.
    pub comm: String,
}

/// A session a provider CLI's child took part in, recorded while the CLI lived: its id (the pid of its leader) and that
/// leader's starttime, which tells a session id recycled since from the one recorded.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecordedSession {
    pub sid: i64,
    pub leader_starttime: i64,
}

/// A provider CLI's own process group, recorded while it lived: its id (the CLI's pid, as it leads the group) and the CLI's
/// starttime.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RecordedGroup {
    pub pgid: i64,
    pub leader_starttime: i64,
}

/// One process recorded while the CLI lived: by pid, and by the starttime that makes it this process.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RecordedProcess {
    pub pid: i64,
    pub starttime: i64,
}

/// What a sweep may take: any of these scopes, each optional ([`find_leftover_processes`]).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LeftoverScope {
    pub sessions: Vec<RecordedSession>,
    pub group: Option<RecordedGroup>,
    pub processes: Vec<RecordedProcess>,
}

/// The kernel as this module sees it: `/proc` files, `process.kill`, `process.platform`. TS's tests patch Node's own functions;
/// `leftover_processes_testing::mock_proc` replaces this instead, for its thread.
#[async_trait(?Send)]
pub(crate) trait Kernel {
    /// `process.platform`.
    fn platform(&self) -> &'static str;
    /// `readdir(path)`.
    async fn readdir(&self, path: &str) -> Result<Vec<String>>;
    /// `readFile(path)`: the raw bytes.
    async fn read_file(&self, path: &str) -> Result<Vec<u8>>;
    /// `process.kill(pid, signal)`.
    fn kill(&self, pid: i64, signal: Signal) -> Result<()>;
}

struct RealKernel;
#[async_trait(?Send)]
impl Kernel for RealKernel {
    fn platform(&self) -> &'static str {
        rt::process::platform()
    }
    async fn readdir(&self, path: &str) -> Result<Vec<String>> {
        rt::fs::readdir(path).await
    }
    async fn read_file(&self, path: &str) -> Result<Vec<u8>> {
        rt::fs::read_file(path).await
    }
    fn kill(&self, pid: i64, signal: Signal) -> Result<()> {
        rt::process::kill(pid, signal)
    }
}

thread_local! {
    static KERNEL: RefCell<Rc<dyn Kernel>> = RefCell::new(Rc::new(RealKernel));
}

/// The kernel in force on this thread.
fn kernel() -> Rc<dyn Kernel> {
    KERNEL.with_borrow(Rc::clone)
}

/// Puts `next` (`None`: the real one) in force on this thread; answers the one it replaces.
pub(crate) fn set_kernel(next: Option<Rc<dyn Kernel>>) -> Rc<dyn Kernel> {
    KERNEL.replace(next.unwrap_or_else(|| Rc::new(RealKernel)))
}

/// The fields of `/proc/<pid>/stat` the sweep needs; `None` for anything unparsable.
pub fn parse_stat(content: &str) -> Option<ProcStat> {
    // comm (field 2) may hold spaces and parentheses: everything after the LAST ')' is the fixed-format tail, starting with state
    // (field 3).
    let close = content.rfind(')')?;
    let mut tail = content[close + 1..].chars();
    tail.next();
    let fields: Vec<&str> = tail.as_str().split(' ').collect();
    let integer = |index: usize| fields.get(index).map(|field| num::number(field)).filter(|number| num::is_integer(*number)).map(|number| number as i64);
    let (ppid, pgid, sid, starttime) = (integer(1)?, integer(2)?, integer(3)?, integer(19)?);
    let state = fields.first().filter(|state| !state.is_empty())?.to_string();
    let comm = content.find('(').filter(|open| *open < close).map_or("", |open| &content[open + 1..close]).to_owned();
    Some(ProcStat { starttime, state, ppid, pgid, sid, comm })
}

/// `/proc`, through the kernel in force. Unreadable entries (another user's environment, a pid gone mid-read) are `None`.
mod proc {
    use super::{ProcStat, buffer, is_lifeline_watcher, kernel, num, parse_stat};
    use indexmap::IndexSet;

    // latin1: an environment is bytes, and the marker is ASCII; a non-UTF-8 value elsewhere in it must not be able to hide it.
    async fn read_text(path: String) -> Option<String> {
        kernel().read_file(&path).await.ok().map(|bytes| buffer::to_latin1(&bytes))
    }

    fn pid(entry: &str) -> Option<i64> {
        Some(num::number(entry)).filter(|number| num::is_integer(*number) && *number > 1.0).map(|number| number as i64)
    }

    pub async fn pids() -> Vec<i64> {
        kernel().readdir("/proc").await.unwrap_or_default().iter().filter_map(|entry| pid(entry)).collect()
    }

    pub async fn environ(pid: i64) -> Option<String> {
        read_text(format!("/proc/{pid}/environ")).await
    }

    /// Whether `pid` is the CLI's lifeline watcher (`lifeline.rs`), which nothing here takes.
    pub async fn lifeline(pid: i64) -> bool {
        read_text(format!("/proc/{pid}/cmdline")).await.is_some_and(|cmdline| is_lifeline_watcher(&cmdline))
    }

    pub async fn stat(pid: i64) -> Option<ProcStat> {
        parse_stat(&read_text(format!("/proc/{pid}/stat")).await?)
    }

    /// [`stat`] of a process that still runs: a zombie, or a dead one, is gone.
    pub async fn running(pid: i64) -> Option<ProcStat> {
        stat(pid).await.filter(super::runs)
    }

    /// Every thread's own list (`CONFIG_PROC_CHILDREN`): a child is listed under the thread that forked it. `None` where there are
    /// no such lists.
    pub async fn children(of: i64) -> Option<Vec<i64>> {
        let Ok(tasks) = kernel().readdir(&format!("/proc/{of}/task")).await else { return Some(Vec::new()) };
        let mut children = IndexSet::new();
        for task in tasks {
            let listed = read_text(format!("/proc/{of}/task/{task}/children")).await?;
            children.extend(listed.split(' ').filter_map(pid));
        }
        Some(children.into_iter().collect())
    }
}

fn runs(stat: &ProcStat) -> bool {
    stat.state != "Z" && stat.state != "X"
}

/// Whether the process `pid` still runs: the one first seen under it. Its starttime is remembered in `seen` (by `key`) at the
/// first look, and a pid recycled since reads as gone. `Some(false)` for a process that is gone (no `/proc` entry, a zombie),
/// `None` when it cannot be told (not Linux, an unreadable entry). Synchronous: one small `/proc` read, for the liveness
/// registry's per-read check.
pub fn process_still_running(pid: i64, seen: &mut IndexMap<String, i64>, key: &str) -> Option<bool> {
    if kernel().platform() != "linux" {
        return None;
    }
    let content = match rt::fs::sync::read_file_to_string(&format!("/proc/{pid}/stat")) {
        Ok(content) => content,
        Err(error) => return matches!(error.code(), Some("ENOENT" | "ESRCH")).then_some(false),
    };
    let stat = parse_stat(&content)?;
    if !runs(&stat) {
        return Some(false);
    }
    match seen.get(key) {
        Some(first) => Some(*first == stat.starttime),
        None => {
            seen.insert(key.to_owned(), stat.starttime);
            Some(true)
        }
    }
}

/// `work` over every item, at most [`READ_CONCURRENCY`] at a time, each taken in order.
async fn each_limited(items: &[i64], work: impl AsyncFn(i64)) {
    let next = Cell::new(0);
    let worker = async || {
        while let Some(item) = items.get(next.get()) {
            next.set(next.get() + 1);
            work(*item).await;
        }
    };
    join_all((0..READ_CONCURRENCY.min(items.len())).map(|_| worker())).await;
}

/// The sessions `parent_pid`'s direct children take part in, recorded now: a provider CLI's, while it lives. A child that leads
/// a session of its own names it; one that stayed in its parent's session names the parent's, except the CLI's lifeline watcher,
/// which names nothing. A gone parent names none. Linux-only; elsewhere, nothing. Never fails.
pub async fn record_child_sessions(parent_pid: i64) -> Vec<RecordedSession> {
    if kernel().platform() != "linux" {
        return Vec::new();
    }
    let Some(parent) = proc::running(parent_pid).await else { return Vec::new() };
    let mut sessions: IndexMap<i64, RecordedSession> = IndexMap::new();
    for child in children_of(parent_pid).await {
        let Some(stat) = proc::running(child).await.filter(|stat| stat.ppid == parent_pid) else { continue };
        // The CLI's lifeline watcher stays in the CLI's own session: it must not put that session (the CLI itself, and whatever
        // runs beside it) in a helper's or a task's scope.
        if proc::lifeline(child).await {
            continue;
        }
        if stat.sid == child {
            sessions.insert(child, RecordedSession { sid: child, leader_starttime: stat.starttime });
            continue;
        }
        if stat.sid == parent.sid {
            let leader = if parent.sid == parent_pid { Some(parent.clone()) } else { proc::running(parent.sid).await };
            if let Some(leader) = leader {
                sessions.insert(parent.sid, RecordedSession { sid: parent.sid, leader_starttime: leader.starttime });
            }
        }
    }
    sessions.into_values().collect()
}

/// The CLI's own process group, recorded now: while `pid` lives and only if it leads its group (a `detached` spawn). `None` for
/// a process in somebody else's group, so a sweep can never reach the group the host itself is in. Linux-only.
pub async fn record_own_group(pid: Option<i64>) -> Option<RecordedGroup> {
    let pid = pid.filter(|pid| kernel().platform() == "linux" && *pid > 1 && *pid != rt::process::pid())?;
    let stat = proc::running(pid).await.filter(|stat| stat.pgid == pid)?;
    Some(RecordedGroup { pgid: pid, leader_starttime: stat.starttime })
}

/// The provider CLI among `parent_pid`'s children (this process's by default): the one whose environment carries `launch_id`'s
/// marker, which is how a CLI another library spawned (the Claude SDK's) is found without its pid. Linux-only.
pub async fn find_launch_root(launch_id: &str, parent_pid: Option<i64>) -> Option<RecordedProcess> {
    if kernel().platform() != "linux" || launch_id.is_empty() {
        return None;
    }
    let parent_pid = parent_pid.unwrap_or_else(rt::process::pid);
    let marker = format!("{AGENT_LAUNCH_ENV_VAR}={launch_id}");
    let mut children = children_of(parent_pid).await;
    children.sort();
    for pid in children {
        let Some(before) = proc::running(pid).await.filter(|stat| stat.ppid == parent_pid) else { continue };
        if !proc::environ(pid).await.is_some_and(|environ| carries(&environ, &marker)) {
            continue;
        }
        if proc::running(pid).await.is_some_and(|after| after.starttime == before.starttime) {
            return Some(RecordedProcess { pid, starttime: before.starttime });
        }
    }
    None
}

/// Whether an environment has the entry `marker` exactly.
fn carries(environ: &str, marker: &str) -> bool {
    environ.split('\0').any(|entry| entry == marker)
}

/// A process and the session its children must be in to be its helpers.
struct Parent {
    pid: i64,
    sid: i64,
}

/// One [`record_helper_processes`] at work.
#[derive(Default)]
struct HelperRecording {
    recorded: IndexMap<i64, RecordedProcess>,
    queue: VecDeque<Parent>,
}

impl HelperRecording {
    /// Record `pid` as a helper when it is `parent`'s child, in `parent`'s session, and no shared daemon.
    async fn admit(&mut self, pid: i64, parent: &Parent) {
        if self.recorded.len() >= MAX_HELPER_PROCESSES || self.recorded.contains_key(&pid) || pid == rt::process::pid() {
            return;
        }
        let Some(before) = proc::running(pid).await.filter(|stat| stat.ppid == parent.pid && stat.sid == parent.sid) else { return };
        let Some(environ) = proc::environ(pid).await else { return };
        if is_shared_daemon(&environ, &before.comm) || proc::lifeline(pid).await {
            return;
        }
        let helper = RecordedProcess { pid, starttime: before.starttime };
        if !still_runs(&helper).await {
            return;
        }
        self.recorded.insert(pid, helper);
        self.queue.push_back(Parent { pid, sid: before.sid });
    }
}

/// The CLI's helper processes, recorded now, while the CLI lives.
///
/// With nothing `known`, the roots are `cli`'s direct children as they are now: called once the CLI's session has opened and
/// before any of the user's work ran, they are its MCP servers. With some `known`, the roots are those of them still running,
/// never a NEW child of the CLI, which is the user's work by then. From each root its descendants are added while they stay in
/// their parent's session, and never a shared daemon nor anything under one. Answers `known` (still running) plus what was
/// found, by pid, bounded. A recording refreshed while the helpers live catches the server a wrapper started before the
/// wrapper's exit orphans it. Linux-only.
pub async fn record_helper_processes(cli: RecordedProcess, known: &[RecordedProcess]) -> Vec<RecordedProcess> {
    if kernel().platform() != "linux" {
        return Vec::new();
    }
    let mut helpers = HelperRecording::default();
    if known.is_empty() {
        if !still_runs(&cli).await {
            return Vec::new();
        }
        // The CLI's children are its helpers whatever session each leads.
        for child in children_of(cli.pid).await {
            if let Some(stat) = proc::running(child).await.filter(|stat| stat.ppid == cli.pid) {
                helpers.admit(child, &Parent { pid: cli.pid, sid: stat.sid }).await;
            }
        }
    } else {
        for entry in known {
            let Some(current) = proc::running(entry.pid).await.filter(|current| current.starttime == entry.starttime) else { continue };
            helpers.recorded.insert(entry.pid, *entry);
            helpers.queue.push_back(Parent { pid: entry.pid, sid: current.sid });
        }
    }
    while helpers.recorded.len() < MAX_HELPER_PROCESSES
        && let Some(parent) = helpers.queue.pop_front()
    {
        for child in children_of(parent.pid).await {
            helpers.admit(child, &parent).await;
        }
    }
    let mut recorded: Vec<_> = helpers.recorded.into_values().collect();
    recorded.sort_by_key(|entry| entry.pid);
    recorded
}

/// `pid`'s children, by the per-thread lists or, without them, by a scan of every parent.
async fn children_of(pid: i64) -> Vec<i64> {
    if let Some(listed) = proc::children(pid).await {
        return listed;
    }
    let found = RefCell::new(Vec::new());
    each_limited(&proc::pids().await, async |candidate| {
        if proc::running(candidate).await.is_some_and(|stat| stat.ppid == pid) {
            found.borrow_mut().push(candidate);
        }
    })
    .await;
    found.into_inner()
}

fn scope_is_empty(scope: &LeftoverScope) -> bool {
    scope.sessions.is_empty() && scope.group.is_none() && scope.processes.is_empty()
}

/// A live leader must be the one recorded; a gone one leaves its members to their marker. `stat` is `pid`'s own.
async fn leader_matches(stat: &ProcStat, pid: i64, leader_pid: i64, leader_starttime: i64) -> bool {
    if leader_pid == pid {
        return stat.starttime == leader_starttime;
    }
    proc::running(leader_pid).await.is_none_or(|leader| leader.starttime == leader_starttime)
}

/// Every live process in `scope` whose environment carries `AGENT_LAUNCH_ENV_VAR=<launch_id>` exactly and that is no shared
/// daemon, in pid order, this process excluded. Only a candidate in the scope has its environment read. In scope means one of:
/// - in a recorded session; a session whose leader still lives must have the recorded leader; one whose leader is gone is taken
///   on its members' marker;
/// - in the recorded group, by the same leader rule;
/// - a recorded process, still under its recorded starttime.
pub async fn find_leftover_processes(launch_id: &str, scope: &LeftoverScope) -> Vec<RecordedProcess> {
    if launch_id.is_empty() || scope_is_empty(scope) {
        return Vec::new();
    }
    let by_sid: IndexMap<i64, RecordedSession> = scope.sessions.iter().map(|session| (session.sid, *session)).collect();
    let by_pid: IndexMap<i64, RecordedProcess> = scope.processes.iter().map(|entry| (entry.pid, *entry)).collect();
    let marker = format!("{AGENT_LAUNCH_ENV_VAR}={launch_id}");
    let in_scope = async |pid: i64, stat: &ProcStat| {
        if by_pid.get(&pid).is_some_and(|recorded| recorded.starttime == stat.starttime) {
            return true;
        }
        if let Some(session) = by_sid.get(&stat.sid)
            && leader_matches(stat, pid, stat.sid, session.leader_starttime).await
        {
            return true;
        }
        match scope.group {
            Some(group) => stat.pgid == group.pgid && leader_matches(stat, pid, group.pgid, group.leader_starttime).await,
            None => false,
        }
    };
    // Recorded processes alone are looked up by pid; a session or a group needs every pid.
    let mut candidates = if by_sid.is_empty() && scope.group.is_none() { by_pid.keys().copied().collect() } else { proc::pids().await };
    candidates.retain(|pid| *pid != rt::process::pid());
    let found = RefCell::new(Vec::new());
    each_limited(&candidates, async |pid| {
        let Some(before) = proc::running(pid).await else { return };
        if !in_scope(pid, &before).await {
            return;
        }
        let Some(environ) = proc::environ(pid).await else { return };
        if !carries(&environ, &marker) || is_shared_daemon(&environ, &before.comm) || proc::lifeline(pid).await {
            return;
        }
        if proc::running(pid).await.is_some_and(|after| after.starttime == before.starttime) {
            found.borrow_mut().push(RecordedProcess { pid, starttime: before.starttime });
        }
    })
    .await;
    let mut found = found.into_inner();
    found.sort_by_key(|entry| entry.pid);
    found
}

/// What [`stop_leftover_processes`] stops. TS's `StopLeftoversOptions extends LeftoverScope`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StopLeftoversOptions {
    /// Empty: nothing is read or signalled.
    pub scope: LeftoverScope,
    /// The launch whose leftovers are stopped: the value its launch env gave the marker.
    pub launch_id: String,
    /// SIGTERM, then SIGKILL this long after. Defaults to `spawn.rs`'s grace.
    pub grace_ms: Option<i64>,
}

/// What a sweep did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LeftoverSweepResult {
    /// Processes the first scan found carrying the marker in a recorded session.
    pub found: i64,
    /// SIGTERMs sent.
    pub terminated: i64,
    /// SIGKILLs sent: what outlived the grace, by a fresh scan.
    pub killed: i64,
}

impl LeftoverSweepResult {
    /// What several sweeps did together.
    pub(crate) fn total(results: &[Self]) -> Self {
        results.iter().fold(Self::default(), |sum, result| Self {
            found: sum.found + result.found,
            terminated: sum.terminated + result.terminated,
            killed: sum.killed + result.killed,
        })
    }
}

/// Whether `target` still runs, and is still the process recorded.
async fn still_runs(target: &RecordedProcess) -> bool {
    proc::running(target.pid).await.is_some_and(|current| current.starttime == target.starttime)
}

/// Signal each target still the process the scan saw; the count of signals sent.
async fn signal_all(targets: &[RecordedProcess], signal: Signal) -> i64 {
    let mut sent = 0;
    for target in targets {
        // A failure: gone already (ESRCH), or not ours (EPERM); nothing to do either way.
        if still_runs(target).await && kernel().kill(target.pid, signal).is_ok() {
            sent += 1;
        }
    }
    sent
}

/// Wait until none of `targets` runs any more, or `window_ms` has passed.
async fn wait_gone(targets: &[RecordedProcess], window_ms: i64) {
    let deadline = now_ms() + window_ms;
    let mut alive = targets.to_vec();
    loop {
        let mut still = Vec::new();
        for target in alive {
            if still_runs(&target).await {
                still.push(target);
            }
        }
        alive = still;
        if alive.is_empty() || now_ms() >= deadline {
            return;
        }
        sleep(POLL_MS.min((deadline - now_ms()).max(0))).await;
    }
}

/// Stop what `launch_id` left behind in its scope: SIGTERM each, wait until they are gone or the grace runs out, then SIGKILL
/// whatever a FRESH scan of the same scope still finds (a dying tree may start something on its way out), and wait once more, as
/// long again, for the kernel to finish them. Each signal is preceded by a starttime check against the scan that found the pid.
/// Never fails: a process that is gone or not ours to signal is not an error here.
pub async fn stop_leftover_processes(options: StopLeftoversOptions) -> LeftoverSweepResult {
    let StopLeftoversOptions { scope, launch_id, grace_ms } = options;
    if kernel().platform() != "linux" || scope_is_empty(&scope) {
        return LeftoverSweepResult::default();
    }
    let grace_ms = grace_ms.unwrap_or(DEFAULT_KILL_GRACE_MS);

    let found = find_leftover_processes(&launch_id, &scope).await;
    if found.is_empty() {
        return LeftoverSweepResult::default();
    }
    let terminated = signal_all(&found, SIGTERM).await;
    wait_gone(&found, grace_ms).await;
    let stubborn = find_leftover_processes(&launch_id, &scope).await;
    let killed = signal_all(&stubborn, SIGKILL).await;
    if killed > 0 {
        wait_gone(&stubborn, grace_ms).await;
    }
    LeftoverSweepResult { found: found.len() as i64, terminated, killed }
}

/// The options of [`stop_thread_provider_groups`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StopThreadProviderGroupsOptions {
    /// As [`StopLeftoversOptions::grace_ms`].
    pub grace_ms: Option<i64>,
}

/// Host updates (spec 2026-11-01 P2.3 R17, P2.5 I4): before a host adopts a thread another host served, the provider CLIs that
/// host may have left running for it are stopped, exactly as each CLI's lifeline does when its host dies, so a resumed session
/// never runs beside an old one. Found by their lifeline watchers: one per local launch, carrying the launch's environment (the
/// thread's id and the launch marker) in the CLI's own process group. Only what carries that launch's marker in that group is
/// signalled; never this process's own group, never a shared daemon. Box launches have no local process. Linux-only; never
/// fails.
pub async fn stop_thread_provider_groups(thread_id: &str, options: StopThreadProviderGroupsOptions) -> LeftoverSweepResult {
    if kernel().platform() != "linux" || thread_id.is_empty() {
        return LeftoverSweepResult::default();
    }
    let own_pid = rt::process::pid();
    let own = proc::stat(own_pid).await;
    let session_mark = format!("{SESSION_ID_ENV_VAR}={thread_id}");
    let launch_prefix = format!("{AGENT_LAUNCH_ENV_VAR}=");
    let groups: RefCell<IndexMap<i64, (RecordedGroup, String)>> = RefCell::default();
    each_limited(&proc::pids().await, async |pid| {
        if pid == own_pid || !proc::lifeline(pid).await {
            return;
        }
        let environ = proc::environ(pid).await.unwrap_or_default();
        if !carries(&environ, &session_mark) {
            return;
        }
        let launch_id = environ.split('\0').find_map(|entry| entry.strip_prefix(&launch_prefix)).unwrap_or_default();
        let Some(stat) = proc::running(pid).await.filter(|_| !launch_id.is_empty()) else { return };
        if own.as_ref().is_some_and(|own| stat.pgid == own.pgid) {
            return;
        }
        let leader_starttime = proc::running(stat.pgid).await.map_or(-1, |leader| leader.starttime);
        groups.borrow_mut().insert(stat.pgid, (RecordedGroup { pgid: stat.pgid, leader_starttime }, launch_id.to_owned()));
    })
    .await;
    let results = rt::promise::all_settled(groups.into_inner().into_values().map(|(group, launch_id)| {
        stop_leftover_processes(StopLeftoversOptions {
            scope: LeftoverScope { group: Some(group), ..Default::default() },
            launch_id,
            grace_ms: options.grace_ms,
        })
    }))
    .await;
    LeftoverSweepResult::total(&results)
}

#[cfg(test)]
#[path = "leftover_processes_test.rs"]
mod leftover_processes_test;

#[cfg(test)]
#[path = "lifeline_test.rs"]
mod lifeline_test;

#[cfg(test)]
#[path = "process_still_running_test.rs"]
mod process_still_running_test;
