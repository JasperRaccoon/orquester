//! Port of apps/daemon/src/agent-host/orchestration/leftover-work.ts
//!
//! Agent host: what a dead process left running, and the rows that close it (spec §3.1 "a running state never outlives its process", §3.3).
//!
//! An adapter settles its own work when its session ends cleanly. A host that is killed (a crash, an OOM, a deploy's hard stop) runs none
//! of that, and the log keeps the requests, calls and tasks that process owned open for good. So the orchestrator appends, on a thread's
//! first load in a host lifetime, the rows its last process never wrote; this module derives them from the fold.
//!
//! Pure: no clock, no ids, no I/O of its own. The caller hands in both.
use indexmap::IndexSet;
use orq_api_agent_chat_13::api_pkg::agent_chat::{ThreadActivityItem, ThreadFoldState};

/// One row that ends one unit of leftover work: a `thread.activity-appended` payload's activity.
#[derive(Clone, Debug, PartialEq)]
pub struct LeftoverClosing {
    /// `request:<requestId>`, `call:<toolUseId>` or `task:<taskId>`: one per unit, so a caller can skip what it closed.
    pub key: String,
    pub activity: ThreadActivityItem,
    /// The request a resolution closes: its event's `metadata.requestId`, as the host's own settle writes it.
    pub request_id: Option<String>,
}

/// What [`leftover_work_closings`] needs besides the fold. Set the optional fields on [`LeftoverWorkInput::new`]'s answer.
#[derive(Clone, Copy)]
pub struct LeftoverWorkInput<'a> {
    /// Stamped on every row.
    pub now: &'a str,
    /// The thread's adapter runs background shells and monitors that outlive its process (`AdapterCapabilities`'
    /// `background_shells_outlive_session`, Grok): the process that died did not take them with it. Their closer then says so, `leftRunning`
    /// with this note as its summary, never a bare "stopped" for work that runs on.
    pub background_left_running_note: Option<&'a str>,
    /// A fresh activity id, asked once per row.
    pub next_id: &'a dyn Fn() -> String,
    /// Keys of units already closed: a later pass skips them.
    pub closed: Option<&'a IndexSet<String>>,
    /// The turn a Stop would cancel a parked request in: the one the head said was running before the caller wrote anything. `None`: the
    /// head's own; a caller that settles the turn first (the orphaned-thread reconcile) names the turn it settled. `Some(None)`: no turn.
    pub running_turn_id: Option<Option<&'a str>>,
}
impl<'a> LeftoverWorkInput<'a> {
    /// `{ now, nextId }`.
    pub fn new(now: &'a str, next_id: &'a dyn Fn() -> String) -> Self {
        Self { now, background_left_running_note: None, next_id, closed: None, running_turn_id: None }
    }
}

/// The rows that close what `state` shows running: the parked requests, then the open calls, then the active tasks. Empty when nothing is.
/// Reads the state's head, activities and pending requests only.
///
/// The roster lists at most `ROSTER_LIMIT` rows, live ones first, so a thread with more running tasks than that shows the rest only once
/// these are closed: fold these rows on and ask again, with [`LeftoverWorkInput::closed`].
pub fn leftover_work_closings(state: &ThreadFoldState, input: LeftoverWorkInput<'_>) -> Vec<LeftoverClosing> {
    let _ = (state, input);
    todo!()
}

/// The `runtime.warning` row that tells the user which background work stopped.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoppedWorkNotice {
    pub summary: String,
    pub detail: String,
}

/// One task [`stopped_work_notice`] names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoppedWorkTask {
    pub name: String,
    /// A background task, not an agent.
    pub background: bool,
}

/// The one row a thread's first load writes after its closings when they stopped BACKGROUND work (a subagent, a background shell) that died
/// with the process that ran it. `None` when no task was closed; a task left running did not stop.
pub fn background_work_stopped_notice(closings: &[LeftoverClosing]) -> Option<StoppedWorkNotice> {
    let _ = closings;
    todo!()
}

/// The notice for background work, each task by name, that stopped with the agent host: a dead process's work the next host closed
/// ([`background_work_stopped_notice`]), or what a host's own teardown stopped. `None` for none.
pub fn stopped_work_notice(tasks: &[StoppedWorkTask]) -> Option<StoppedWorkNotice> {
    let _ = tasks;
    todo!()
}

/// The note a closer left running says ([`LeftoverWorkInput::background_left_running_note`]). Settings → System lists such processes from
/// `/proc`, so only Linux points there. `platform`: `None` is this process's.
pub fn left_running_after_host_stop_note(platform: Option<&str>) -> &'static str {
    if platform.unwrap_or_else(|| rt::process::platform()) == "linux" {
        "Left running when the agent host stopped — stop it from Settings → System."
    } else {
        "Left running when the agent host stopped."
    }
}

/// The `task.started` rows that give a settled agent the launch id an older host never wrote on its start. Empty for anything but an
/// OpenCode, Codex or Grok thread (the head's adapter), and once per agent: the row names a launch id, so the next load finds none. Pure:
/// `next_id` is asked once per row. Reads the state's head and activities only.
pub fn legacy_launch_starts(state: &ThreadFoldState, next_id: &dyn Fn() -> String) -> Vec<ThreadActivityItem> {
    let _ = (state, next_id);
    todo!()
}
