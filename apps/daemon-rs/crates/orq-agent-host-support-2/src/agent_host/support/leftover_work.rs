//! Port of apps/daemon/src/agent-host/support/leftover-work.ts
//!
//! The user's work a provider's earlier launches of one thread left running, remembered until the USER ends the thread's
//! session.
//!
//! A Grok session's end stops the work its agent started (its shells, the dev servers they run) only when the user ends it: at a
//! deploy, a restart or a crash that work runs on. So a LATER user end (the session stop command, a closed tab) must still reach
//! what those launches left: each launch's task sessions, recorded while its CLI lived under the launch's marker, are kept here,
//! and that end sweeps every one with the identity checks a live sweep makes ([`stop_leftover_processes`]).
//!
//! The file (`<thread dir>/leftover-work.json`, 0600, rewritten atomically, and only while the thread's directory exists: a late
//! record must not raise a thread the store deleted) is the adapter's own: never `binding.json`, which has one writer. It is
//! bounded and read entry-wise tolerantly: a file this host did not write reads as nothing. Losing it loses only the later
//! sweep: Settings → System lists and kills every marked orphan whatever this file says.
//!
//! [`stop_leftover_processes`]: super::leftover_processes::stop_leftover_processes
use super::leftover_processes::{LeftoverSweepResult, RecordedGroup, RecordedProcess, RecordedSession};
use rt::Result;
use serde::{Deserialize, Serialize};

/// The launches a thread remembers: the last few, newest last.
const LEFTOVER_WORK_LAUNCHES: usize = 8;

/// The sessions one launch keeps: the newest, a bound on a runaway fleet of shells.
const LEFTOVER_WORK_SESSIONS: usize = 64;

const LEFTOVER_WORK_VERSION: i64 = 1;

/// One launch's recorded task sessions.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LeftoverLaunch {
    /// The value its launch env gave the marker (`ORQUESTER_AGENT_LAUNCH`).
    pub launch_id: String,
    /// When it was last recorded (ISO): informational only.
    pub recorded_at: String,
    pub sessions: Vec<RecordedSession>,
}

/// The launches a file holds, oldest first; nothing for a file that is missing, unreadable or not this host's.
pub async fn read_leftover_work(path: &str) -> Vec<LeftoverLaunch> {
    todo!()
}

/// Remember a launch's task sessions: merged with what the launch recorded before (by session id), the launch moved to the
/// newest place, the oldest launches dropped past the bound. Atomic and 0600, and only into a thread directory that still
/// exists. Records and sweeps of one file run one at a time, in the order they were started.
pub async fn record_leftover_work(path: &str, launch: LeftoverLaunch) -> Result<()> {
    todo!()
}

/// TS `Omit<StopLeftoversOptions, "launchId" | "sessions">`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SweepLeftoverWorkOptions {
    pub group: Option<RecordedGroup>,
    pub processes: Vec<RecordedProcess>,
    /// SIGTERM, then SIGKILL this long after. Defaults to `spawn.rs`'s grace.
    pub grace_ms: Option<i64>,
}

/// The user ended the thread's session: stop everything its remembered launches left running, each by its own marker in its own
/// sessions, all launches at once so that a close waits one grace window, then forget them. Never fails; what could not be read
/// or signalled is still in Settings → System.
pub async fn sweep_leftover_work(path: &str, options: SweepLeftoverWorkOptions) -> LeftoverSweepResult {
    todo!()
}
