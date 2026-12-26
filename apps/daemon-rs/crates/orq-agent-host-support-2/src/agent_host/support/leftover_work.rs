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
use super::leftover_processes::{
    LeftoverScope, LeftoverSweepResult, RecordedGroup, RecordedProcess, RecordedSession, StopLeftoversOptions, stop_leftover_processes,
};
use indexmap::IndexMap;
use orq_agent_host_support_1::agent_host::store::files::read_file_or_null;
use rt::fs::{self, RmOptions};
use rt::{Deferred, Promise, Result, json, num, path};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::cell::RefCell;
use std::collections::HashMap;
use std::future::Future;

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

/// The file.
#[derive(Serialize)]
struct LeftoverWorkFile<'a> {
    version: i64,
    launches: &'a [LeftoverLaunch],
}

/// A pid above 1: a session id is its leader's pid, and init leads no session of ours.
fn pid(value: &Value) -> Option<i64> {
    value.as_f64().filter(|number| num::is_integer(*number) && *number > 1.0).map(|number| number as i64)
}

fn parse_session(value: &Value) -> Option<RecordedSession> {
    let sid = pid(value.get("sid")?)?;
    let starttime = value.get("leaderStarttime")?.as_f64().filter(|number| number.is_finite())?;
    // A fraction is no process's starttime: kept as one that matches none, never cut to one that could.
    let leader_starttime = if num::is_integer(starttime) { starttime as i64 } else { -1 };
    Some(RecordedSession { sid, leader_starttime })
}

fn parse_launch(value: &Value) -> Option<LeftoverLaunch> {
    let launch_id = value.get("launchId")?.as_str().filter(|id| !id.is_empty())?.to_owned();
    let sessions = value.get("sessions")?.as_array()?.iter().filter_map(parse_session).collect();
    let recorded_at = value.get("recordedAt").and_then(Value::as_str).unwrap_or_default().to_owned();
    Some(LeftoverLaunch { launch_id, recorded_at, sessions })
}

fn parse_leftover_work(text: &str) -> Option<Vec<LeftoverLaunch>> {
    let parsed = json::parse(text).ok()?;
    if parsed.get("version")?.as_f64() != Some(LEFTOVER_WORK_VERSION as f64) {
        return None;
    }
    Some(parsed.get("launches")?.as_array()?.iter().filter_map(parse_launch).collect())
}

/// The launches a file holds, oldest first; nothing for a file that is missing, unreadable or not this host's.
pub async fn read_leftover_work(path: &str) -> Vec<LeftoverLaunch> {
    let text = read_file_or_null(path).await.ok().flatten();
    text.and_then(|text| parse_leftover_work(&text)).unwrap_or_default()
}

/// Rewrite `path` atomically (a sibling temp, fsync, rename over, 0600) ONLY while its directory, the thread's, exists; once the
/// store deleted the thread, nothing is written. `atomic_write_file` creates the directory it writes into: a record landing after
/// a closed tab's deletion would raise a ghost the store's `list_threads` lists at the next boot.
async fn write_into_existing_dir(path: &str, contents: &str) -> Result<()> {
    let name = format!(".{}.{}.{}.tmp", path::basename(path), rt::process::pid(), rt::crypto::random_uuid());
    let tmp = path::join(&[&path::dirname(path), &name]);
    let handle = match fs::open_with_mode(&tmp, "wx", 0o600).await {
        Ok(handle) => handle,
        Err(error) if error.code() == Some("ENOENT") => return Ok(()),
        Err(error) => return Err(error),
    };
    let written = async {
        handle.write_file(contents).await?;
        handle.sync().await
    }
    .await;
    handle.close().await?;
    written?;
    if let Err(error) = fs::rename(&tmp, path).await {
        let _ = fs::rm(&tmp, RmOptions::FORCE).await;
        if error.code() != Some("ENOENT") {
            return Err(error);
        }
    }
    Ok(())
}

thread_local! {
    /// One writer per file at a time: a record and a sweep of one thread never interleave.
    static CHAINS: RefCell<HashMap<String, Promise<()>>> = RefCell::default();
}

/// Runs `work` once everything queued before it on `path` has ended. Once started it runs to its end, even if the answer is dropped.
async fn serialised<T: Clone + 'static>(path: &str, work: impl Future<Output = T> + 'static) -> T {
    let path = path.to_owned();
    let settled = Deferred::new();
    let previous = CHAINS.with_borrow_mut(|chains| chains.insert(path.clone(), settled.promise()));
    rt::spawn(async move {
        if let Some(previous) = previous {
            previous.await;
        }
        let result = work.await;
        settled.resolve(());
        CHAINS.with_borrow_mut(|chains| {
            if chains.get(&path).is_some_and(|last| last.ptr_eq(&settled.promise())) {
                chains.remove(&path);
            }
        });
        result
    })
    .await
}

/// `list.slice(-count)`.
fn newest<T>(mut list: Vec<T>, count: usize) -> Vec<T> {
    list.drain(..list.len().saturating_sub(count));
    list
}

/// Remember a launch's task sessions: merged with what the launch recorded before (by session id), the launch moved to the
/// newest place, the oldest launches dropped past the bound. Atomic and 0600, and only into a thread directory that still
/// exists. Records and sweeps of one file run one at a time, in the order they were started.
pub async fn record_leftover_work(path: &str, launch: LeftoverLaunch) -> Result<()> {
    let file = path.to_owned();
    serialised(path, async move {
        let mut launches = read_leftover_work(&file).await;
        let previous = launches.iter().find(|entry| entry.launch_id == launch.launch_id);
        let mut sessions: IndexMap<i64, RecordedSession> = IndexMap::new();
        for session in previous.into_iter().flat_map(|entry| &entry.sessions).chain(&launch.sessions) {
            sessions.shift_remove(&session.sid);
            sessions.insert(session.sid, *session);
        }
        let merged = LeftoverLaunch {
            sessions: newest(sessions.into_values().collect(), LEFTOVER_WORK_SESSIONS),
            launch_id: launch.launch_id,
            recorded_at: launch.recorded_at,
        };
        launches.retain(|entry| entry.launch_id != merged.launch_id);
        launches.push(merged);
        let launches = newest(launches, LEFTOVER_WORK_LAUNCHES);
        let contents = json::stringify(&LeftoverWorkFile { version: LEFTOVER_WORK_VERSION, launches: &launches });
        write_into_existing_dir(&file, &format!("{contents}\n")).await
    })
    .await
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
    let file = path.to_owned();
    serialised(path, async move {
        // Every launch at once: one after another, eight launches kept a closing tab waiting eight times as long. Their processes
        // are disjoint (each sweep takes only its own launch's marker), so nothing is signalled twice.
        let results = rt::promise::all_settled(read_leftover_work(&file).await.into_iter().map(|launch| {
            stop_leftover_processes(StopLeftoversOptions {
                scope: LeftoverScope { sessions: launch.sessions, group: options.group, processes: options.processes.clone() },
                launch_id: launch.launch_id,
                grace_ms: options.grace_ms,
            })
        }))
        .await;
        let _ = fs::rm(&file, RmOptions::FORCE).await;
        LeftoverSweepResult::total(&results)
    })
    .await
}

#[cfg(test)]
#[path = "leftover_work_test.rs"]
mod leftover_work_test;
