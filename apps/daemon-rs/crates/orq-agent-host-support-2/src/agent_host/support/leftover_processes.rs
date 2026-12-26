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
use indexmap::IndexMap;
use rt::Result;
use rt::process::Signal;
use serde::{Deserialize, Serialize};
use std::cell::RefCell;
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
    todo!()
}

/// Whether the process `pid` still runs: the one first seen under it. Its starttime is remembered in `seen` (by `key`) at the
/// first look, and a pid recycled since reads as gone. `Some(false)` for a process that is gone (no `/proc` entry, a zombie),
/// `None` when it cannot be told (not Linux, an unreadable entry). Synchronous: one small `/proc` read, for the liveness
/// registry's per-read check.
pub fn process_still_running(pid: i64, seen: &mut IndexMap<String, i64>, key: &str) -> Option<bool> {
    todo!()
}

/// The sessions `parent_pid`'s direct children take part in, recorded now: a provider CLI's, while it lives. A child that leads
/// a session of its own names it; one that stayed in its parent's session names the parent's, except the CLI's lifeline watcher,
/// which names nothing. A gone parent names none. Linux-only; elsewhere, nothing. Never fails.
pub async fn record_child_sessions(parent_pid: i64) -> Vec<RecordedSession> {
    todo!()
}

/// The CLI's own process group, recorded now: while `pid` lives and only if it leads its group (a `detached` spawn). `None` for
/// a process in somebody else's group, so a sweep can never reach the group the host itself is in. Linux-only.
pub async fn record_own_group(pid: Option<i64>) -> Option<RecordedGroup> {
    todo!()
}

/// The provider CLI among `parent_pid`'s children (this process's by default): the one whose environment carries `launch_id`'s
/// marker, which is how a CLI another library spawned (the Claude SDK's) is found without its pid. Linux-only.
pub async fn find_launch_root(launch_id: &str, parent_pid: Option<i64>) -> Option<RecordedProcess> {
    todo!()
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
    todo!()
}

/// Every live process in `scope` whose environment carries `AGENT_LAUNCH_ENV_VAR=<launch_id>` exactly and that is no shared
/// daemon, in pid order, this process excluded. Only a candidate in the scope has its environment read. In scope means one of:
/// - in a recorded session; a session whose leader still lives must have the recorded leader; one whose leader is gone is taken
///   on its members' marker;
/// - in the recorded group, by the same leader rule;
/// - a recorded process, still under its recorded starttime.
pub async fn find_leftover_processes(launch_id: &str, scope: &LeftoverScope) -> Vec<RecordedProcess> {
    todo!()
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

/// Stop what `launch_id` left behind in its scope: SIGTERM each, wait until they are gone or the grace runs out, then SIGKILL
/// whatever a FRESH scan of the same scope still finds (a dying tree may start something on its way out), and wait once more, as
/// long again, for the kernel to finish them. Each signal is preceded by a starttime check against the scan that found the pid.
/// Never fails: a process that is gone or not ours to signal is not an error here.
pub async fn stop_leftover_processes(options: StopLeftoversOptions) -> LeftoverSweepResult {
    todo!()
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
    todo!()
}
