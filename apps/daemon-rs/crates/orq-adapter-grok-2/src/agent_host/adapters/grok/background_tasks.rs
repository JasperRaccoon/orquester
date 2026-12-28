//! Port of apps/daemon/src/agent-host/adapters/grok/background-tasks.ts
//!
//! Grok adapter: background tasks, the shells and monitors the CLI runs, from the reports that start and end them (`background_tasks`
//! snapshots, `_x.ai/task_backgrounded`, `_x.ai/task_completed`, `_x.ai/monitor_event`) and a tool call's answers about them (T3's
//! reader: a start, a poll, a kill; a poll or a kill may name a subagent too); every end written and by whom, so a finished task
//! never starts again and one the adapter closed counts live again on the CLI's word; and the shells a subagent's end leaves
//! running. `normalize.rs` routes the reports here.
use super::normalizer_state::{ACP_RAW_SOURCE, GrokNormalizerState, as_record, event, evict_oldest, text_argument};
use super::subagents::{
    HeldSpawnCall, close_subagent, join_held_spawn, subagent_answer_text, subagent_from_snapshot, subagent_linkage, subagent_named,
    subagent_of_background_task, subagent_report,
};
use super::tool_calls::is_terminal_tool_status;
use indexmap::IndexSet;
use orq_adapter_grok_1::agent_host::adapters::grok::acp::generated::schema::ToolCallStatus;
use orq_adapter_grok_1::agent_host::adapters::grok::acp::generated::xai::{XaiBackgroundTask, XaiBackgroundTaskKind};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    RuntimeEvent, RuntimeEventBody, RuntimeEventRaw, RuntimeTaskCompletedStatus, RuntimeTaskStatus, RuntimeWarningPayload, TaskAgentKind,
    TaskAgentLinkage, TaskCompletedPayload, TaskProgressPayload, TaskStartedPayload, TaskUpdatedPayload,
};
use rt::str16;
use serde_json::{Map, Value, json};
use std::cell::RefCell;
use std::rc::Rc;

/// Where a background task was started: `session` is the ACP session whose frames report it (`""` for the parent, a child's session
/// id for a subagent's own shell) and `owner` the agent that session is. A `background_tasks` snapshot lists one session's tasks only
/// (fixture 16: the child's own snapshot), so "dropped out of the snapshot" means dropped out of ITS session's.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TaskScope {
    pub session: String,
    pub owner: Option<String>,
}

/// The parent session's own tasks.
pub const PARENT_SCOPE: TaskScope = TaskScope { session: String::new(), owner: None };

rt::string_enum! {
    /// A monitor streams events and wakes the agent on each (fixture 20); a shell does neither.
    pub enum BackgroundTaskType { Shell = "shell", Monitor = "monitor" }
}

/// One live background task.
#[derive(Clone, Debug)]
pub struct BackgroundTrack {
    pub task_id: String,
    pub command: String,
    pub task_type: BackgroundTaskType,
    pub scope: TaskScope,
    pub description: Option<String>,
    pub status: RuntimeTaskStatus,
    pub tool_use_id: Option<String>,
    pub output_file: Option<String>,
    /// The shell's own process id, as the CLI's `BackgroundTaskStarted` answer reports it (`rawOutput.pid`, fixture 11). What tells a
    /// quiet shell that still runs from one that is gone (`GrokSession::background_task_live`).
    pub pid: Option<i64>,
    pub turn_id: Option<String>,
    /// Live again on the CLI's word after an end the adapter wrote itself: the roster keeps that end, so no row of this track names a
    /// status that would reopen it.
    pub revived: bool,
    /// A monitor's latest line (`_x.ai/monitor_event`), which its progress row shows.
    pub last_line: Option<String>,
    /// The subagent whose child session started it ended while it ran: from then on its rows name itself, so the liveness registry
    /// counts it on its own (a watch loop's TTL) rather than as covered by an agent no longer live.
    pub owner_ended: bool,
}

/// A track as the state's map holds it: one object, changed in place.
pub type SharedBackgroundTrack = Rc<RefCell<BackgroundTrack>>;

rt::string_enum! {
    /// Who wrote an end. `cli`: the CLI reported it (a poll or kill answer, a snapshot's terminal status, the completion tag, a failed
    /// spawn call). `adapter`: the adapter wrote it itself (Stop, the session's stop, the exit
    /// (`GrokNormalizer::stop_background_tasks`), or a task that dropped out of a snapshot unannounced).
    pub enum TaskEndSource { Cli = "cli", Adapter = "adapter" }
}

/// A background task whose end was written, and by whom.
#[derive(Clone, Debug)]
pub struct EndedTask {
    pub by: TaskEndSource,
    /// A shell the adapter closed itself: its track, to count it live again on the CLI's word.
    pub shell: Option<SharedBackgroundTrack>,
}

/// A snapshot status that says the task no longer runs.
pub fn is_ended_task_status(status: RuntimeTaskStatus) -> bool {
    use RuntimeTaskStatus::{Cancelled, Completed, Failed, Interrupted};
    matches!(status, Completed | Failed | Cancelled | Interrupted)
}

/// How many ended background task ids the normaliser remembers, oldest forgotten first, as with finished tool calls. A task's track
/// is dropped at its end, so this is what tells a snapshot that still lists a finished task from a new task's first sighting.
const ENDED_TASKS_REMEMBERED: usize = 1_024;

/// The `rawOutput` tag of a `monitor` call's answer: `{type: "Monitor", taskId, timeoutMs, persistent}`, captured in fixture 20.
const MONITOR_OUTPUT: &str = "Monitor";

rt::string_enum! {
    /// Where a poll answer says a task stands.
    pub enum PollLifecycle { Running = "running", Completed = "completed", Failed = "failed", Stopped = "stopped" }
}

/// A poll answer's status, as T3's reader maps it (`XAiBackgroundTasks.ts` `lifecycle`): the words, else the exit code; `None` when
/// neither says.
pub fn poll_lifecycle(status: Option<&Value>, exit_code: Option<&Value>) -> Option<PollLifecycle> {
    let words = status.and_then(Value::as_str).map(|status| str16::trim(status).to_lowercase());
    match words.as_deref() {
        Some("pending" | "running") => Some(PollLifecycle::Running),
        Some("completed" | "success" | "succeeded") => Some(PollLifecycle::Completed),
        Some("failed" | "error") => Some(PollLifecycle::Failed),
        Some("stopped" | "killed" | "cancelled") => Some(PollLifecycle::Stopped),
        _ => {
            let code = exit_code.and_then(Value::as_f64).filter(|code| code.is_finite())?;
            Some(if code == 0.0 { PollLifecycle::Completed } else { PollLifecycle::Failed })
        }
    }
}

impl PollLifecycle {
    /// The end it reports; `None` while the task runs.
    pub const fn end(self) -> Option<RuntimeTaskCompletedStatus> {
        match self {
            Self::Running => None,
            Self::Completed => Some(RuntimeTaskCompletedStatus::Completed),
            Self::Failed => Some(RuntimeTaskCompletedStatus::Failed),
            Self::Stopped => Some(RuntimeTaskCompletedStatus::Stopped),
        }
    }
}

/// How a COMPLETED kill answer's entry ends the task it names, or `None` when it ends nothing. Captured (fixture 18, a subagent and a
/// shell): a `KillTask` `Result` is `{task_id, outcome, message}`, `outcome: "killed"` for both. `explicitly_killed` and
/// `kill_result_delivered` are `TaskSnapshot` fields: they ride `_x.ai/task_completed` ([`task_completed`]), never a kill answer. The
/// other kill word, `already_exited` (fixture 27: no status and no exit code), means nobody stopped the task: the kill found it done.
/// The CLI had reported that end first, so the answer ends nothing then (a run already ended gets no second end); for a run whose end
/// the adapter never saw, it is `completed`, or the answer's own terminal status when it carries one.
fn kill_end(result: &Map<String, Value>) -> Option<RuntimeTaskCompletedStatus> {
    match result.get("outcome").and_then(Value::as_str) {
        Some("killed") => Some(RuntimeTaskCompletedStatus::Stopped),
        Some("already_exited") => {
            let lifecycle = poll_lifecycle(result.get("status"), result.get("exit_code"));
            Some(lifecycle.and_then(PollLifecycle::end).unwrap_or(RuntimeTaskCompletedStatus::Completed))
        }
        _ => None,
    }
}

/// A shell's end was written: its track goes, and who wrote it is remembered, with the track itself when the adapter wrote it, so the
/// CLI's later word can count it live again.
pub fn end_shell(state: &GrokNormalizerState, task_id: &str, by: TaskEndSource) {
    let track = state.tasks.borrow_mut().shift_remove(task_id);
    remember_ended_task(state, task_id, by, track.filter(|_| by == TaskEndSource::Adapter));
}

/// Remember an end, oldest first out. The CLI's word is never replaced by the adapter's.
pub fn remember_ended_task(state: &GrokNormalizerState, id: &str, by: TaskEndSource, shell: Option<SharedBackgroundTrack>) {
    let key = id.to_lowercase();
    let mut ended = state.ended_tasks.borrow_mut();
    let previous = ended.shift_remove(&key);
    let entry = if by == TaskEndSource::Cli || previous.is_some_and(|previous| previous.by == TaskEndSource::Cli) {
        EndedTask { by: TaskEndSource::Cli, shell: None }
    } else {
        EndedTask { by, shell }
    };
    ended.insert(key, entry);
    evict_oldest(&mut ended, ENDED_TASKS_REMEMBERED, |_| true);
}

/// Whether any end of the task was written, by the CLI or by the adapter.
pub fn has_ended(state: &GrokNormalizerState, task_id: &str) -> bool {
    state.ended_tasks.borrow().contains_key(&task_id.to_lowercase())
}

/// What a start frame knows that a track the adapter closed may not.
#[derive(Default)]
struct ShellReportFill {
    tool_use_id: Option<String>,
    output_file: Option<String>,
}

/// A CLI report (a snapshot entry with its status, a start frame (no status), a poll answer) naming a shell with no live track: the
/// rows it produces, or `None` when no end of it was written, and so it is a task to start as any other (a poll starts nothing for it).
///
/// One rule, for shells and subagents alike ([`subagent_report`]):
/// - An end the CLI reported is final: nothing starts again.
/// - An end the adapter wrote itself (Stop, the session's stop, the exit, a task dropping out of a snapshot unannounced) is not the
///   CLI's word: a Stop's `session/cancel` leaves a background shell running (fixture 21: a poll 12 s later answered `running`, and the
///   shell outlived the CLI itself), and a deploy must never kill running work, which outranks a duplicate row. So a report that the task
///   still runs counts it live again ([`revive_shell`]), and a report of its end is the CLI's end, remembered as such, with no row: the
///   adapter already wrote one.
fn shell_report(
    state: &GrokNormalizerState,
    task_id: &str,
    status: Option<RuntimeTaskStatus>,
    raw: &RuntimeEventRaw,
    fill: ShellReportFill,
) -> Option<Vec<RuntimeEvent>> {
    let ended = state.ended_tasks.borrow().get(&task_id.to_lowercase()).cloned()?;
    if ended.by == TaskEndSource::Cli {
        return Some(Vec::new());
    }
    if status.is_some_and(is_ended_task_status) {
        remember_ended_task(state, task_id, TaskEndSource::Cli, None);
        return Some(Vec::new());
    }
    if status == Some(RuntimeTaskStatus::Idle) {
        // Resting: the CLI says neither that it runs nor that it ended.
        return Some(Vec::new());
    }
    // No track: an id that named a subagent whose launch is forgotten. Nothing to count live again, so it starts as any new task would.
    let mut track = ended.shell?.borrow().clone();
    track.tool_use_id = track.tool_use_id.or(fill.tool_use_id);
    track.output_file = track.output_file.or(fill.output_file);
    Some(revive_shell(state, track, status.unwrap_or(RuntimeTaskStatus::Running), raw))
}

/// A shell the adapter closed itself that the CLI reports still running: live again, under its own start row re-emitted, which the
/// roster reads as a late delivery (it keeps the adapter's end) and the liveness registry as live work, bounded by its watch-loop TTL
/// and re-armed by further reports.
fn revive_shell(
    state: &GrokNormalizerState,
    track: BackgroundTrack,
    status: RuntimeTaskStatus,
    raw: &RuntimeEventRaw,
) -> Vec<RuntimeEvent> {
    state.ended_tasks.borrow_mut().shift_remove(&track.task_id.to_lowercase());
    let revived = BackgroundTrack { status, revived: true, ..track };
    let started = shell_started(&revived);
    let turn_id = revived.turn_id.clone();
    state.tasks.borrow_mut().insert(revived.task_id.clone(), Rc::new(RefCell::new(revived)));
    vec![event(state, started, turn_id.as_deref(), Some(raw))]
}

/// A shell's or monitor's start row.
fn shell_started(track: &BackgroundTrack) -> RuntimeEventBody {
    let linkage = shell_linkage(&track.task_id, track);
    RuntimeEventBody::TaskStarted(TaskStartedPayload {
        task_id: track.task_id.clone(),
        description: linkage.title.clone(),
        linkage: TaskAgentLinkage { output_file: track.output_file.clone(), ..linkage },
        ..Default::default()
    })
}

/// A shell's or monitor's progress row, described by its title.
fn shell_progress(track: &BackgroundTrack, summary: Option<String>, status: Option<RuntimeTaskStatus>) -> RuntimeEventBody {
    let linkage = shell_linkage(&track.task_id, track);
    RuntimeEventBody::TaskProgress(TaskProgressPayload {
        task_id: track.task_id.clone(),
        description: linkage.title.clone().unwrap_or_default(),
        linkage,
        summary,
        status,
        ..Default::default()
    })
}

/// The shells and monitors an ended agent's child session started and left running. Stamped with the agent, the liveness registry
/// counted them as covered by its entry, which the agent's end just removed, so a server the subagent left running stopped holding a
/// deploy's drain. From here each names itself, and one row says so, with its own tracked status, so a resting (`idle`) one is not
/// re-armed and a running one counts on its own until its own end. One the CLI revived after an end the adapter wrote gets its own
/// start row again instead: a status would reopen the roster's row, which keeps that end.
pub fn orphan_agent_tasks(state: &GrokNormalizerState, agent_task_id: &str) -> Vec<RuntimeEvent> {
    let tasks: Vec<SharedBackgroundTrack> = state.tasks.borrow().values().cloned().collect();
    let mut events = Vec::new();
    for task in tasks {
        let (row, turn_id) = {
            let mut task = task.borrow_mut();
            if task.scope.owner.as_deref() != Some(agent_task_id) || task.owner_ended {
                continue;
            }
            task.owner_ended = true;
            let row = if task.revived { shell_started(&task) } else { shell_progress(&task, task.last_line.clone(), Some(task.status)) };
            (row, task.turn_id.clone())
        };
        events.push(event(state, row, turn_id.as_deref(), None));
    }
    events
}

/// `background_tasks` is a **complete snapshot** of ONE session's background tasks with per-task `status`, so the roster folds it
/// directly instead of inferring a lifecycle from `rawOutput` discriminants the way T3 must. The CLI sends one whenever a task of that
/// session starts or ends, restating every task it lists; a subagent's child session sends its own ([`TaskScope`]), so a task drops
/// out of ITS session's snapshot, never another's.
///
/// An end shows here, in `_x.ai/task_completed`, or in a poll or kill answer. An entry whose id a `spawn_subagent` launch reported is
/// that subagent: its end, or its dropping out once listed, is the agent's end (not seen in any capture, but a subagent's id and a
/// task's share one namespace).
pub fn fold_background_tasks(
    state: &GrokNormalizerState,
    tasks: &[XaiBackgroundTask],
    raw: &RuntimeEventRaw,
    scope: &TaskScope,
) -> Vec<RuntimeEvent> {
    let mut events = Vec::new();
    let mut seen: IndexSet<&str> = IndexSet::new();
    let mut listed_subagents: IndexSet<String> = IndexSet::new();
    for task in tasks {
        if task.task_id.is_empty() {
            continue;
        }
        seen.insert(&task.task_id);
        let status = normalize_task_status(task.status.as_str());
        let existing = state.tasks.borrow().get(&task.task_id).cloned();
        if let Some(existing) = existing {
            events.extend(snapshot_change(state, &existing, task, status, raw));
            continue;
        }
        events.extend(join_held_spawn(state, &task.task_id, HeldSpawnCall::Oldest));
        let subagent_task = state.subagent_ids.borrow().get(&task.task_id.to_lowercase()).cloned();
        if let Some(subagent_task) = subagent_task {
            events.extend(subagent_from_snapshot(state, &subagent_task, status, raw));
            listed_subagents.insert(subagent_task);
            continue;
        }
        if let Some(reported) = shell_report(state, &task.task_id, Some(status), raw, ShellReportFill::default()) {
            events.extend(reported);
            continue;
        }
        if is_ended_task_status(status) {
            // Finished before this session knew it, or its end forgotten since: nothing to start.
            remember_ended_task(state, &task.task_id, TaskEndSource::Cli, None);
            continue;
        }
        let new = NewBackgroundTask {
            task_id: task.task_id.clone(),
            command: task.command.clone(),
            task_type: if task.kind == XaiBackgroundTaskKind::Monitor { BackgroundTaskType::Monitor } else { BackgroundTaskType::Shell },
            scope: scope.clone(),
            status,
            description: task.description.clone(),
            tool_use_id: None,
            output_file: task.output_file.clone(),
            pid: None,
        };
        events.extend(start_background_task(state, new, raw));
    }
    // A task that dropped out of its session's snapshot ended without telling us.
    let tracked: Vec<(String, SharedBackgroundTrack)> =
        state.tasks.borrow().iter().map(|(id, track)| (id.clone(), track.clone())).collect();
    for (task_id, track) in tracked {
        let (linkage, turn_id) = {
            let track = track.borrow();
            if track.scope.session != scope.session || seen.contains(task_id.as_str()) || track.status == RuntimeTaskStatus::Pending {
                continue;
            }
            (shell_linkage(&task_id, &track), track.turn_id.clone())
        };
        end_shell(state, &task_id, TaskEndSource::Adapter);
        let ended = TaskCompletedPayload { linkage, ..TaskCompletedPayload::new(task_id, RuntimeTaskCompletedStatus::Completed) };
        events.push(event(state, RuntimeEventBody::TaskCompleted(ended), turn_id.as_deref(), Some(raw)));
    }
    if scope.session == PARENT_SCOPE.session {
        let subagents: Vec<_> = state.subagents.borrow().values().cloned().collect();
        for track in subagents {
            let dropped_out = {
                let track = track.borrow();
                track.live && track.listed && !listed_subagents.contains(&track.task_id)
            };
            if dropped_out {
                let status = RuntimeTaskCompletedStatus::Completed;
                events.extend(close_subagent(state, &track, status, TaskEndSource::Adapter, None, Some(raw), None));
            }
        }
    }
    events
}

/// A snapshot entry of a task already tracked. A row only when something the roster or the GUI reads changed (its status, its title
/// (`description`, else `command`), its output file) and then exactly one row, carrying all of it; an unchanged entry emits nothing. The
/// CLI restates every task of a session whenever one of them changes, and a `task.updated` is an APPENDED row (its id is its event's), so
/// one per unchanged listing would be pure churn in the parent's and the agent's retention windows.
///
/// Nothing here re-arms liveness, and nothing needs to: a shell is a watch loop the registry's TTL bounds (a snapshot is no heartbeat:
/// the CLI sends one on a start or an end, not while a task runs), a monitor re-arms on its own events ([`monitor_event`]), an agent on
/// its heartbeat ([`subagent_progress`](super::subagents::subagent_progress)). A task the adapter closed and the CLI revived keeps the
/// rule of [`revive_shell`]: its status changes ride a status-less, replaced-in-place `task.progress`, never a status that would reopen
/// the roster's row.
fn snapshot_change(
    state: &GrokNormalizerState,
    track: &SharedBackgroundTrack,
    task: &XaiBackgroundTask,
    status: RuntimeTaskStatus,
    raw: &RuntimeEventRaw,
) -> Vec<RuntimeEvent> {
    let (task_id, turn_id, linkage, revived, status_changed, title_changed, file_changed) = {
        let mut track = track.borrow_mut();
        let status_changed = track.status != status;
        let title_changed = task.description.is_some() && task.description != track.description;
        let file_changed = task.output_file.is_some() && task.output_file != track.output_file;
        if !status_changed && !title_changed && !file_changed {
            return Vec::new();
        }
        track.status = status;
        if title_changed {
            track.description.clone_from(&task.description);
        }
        if file_changed {
            track.output_file.clone_from(&task.output_file);
        }
        let linkage = TaskAgentLinkage { output_file: track.output_file.clone(), ..shell_linkage(&track.task_id, &track) };
        (track.task_id.clone(), track.turn_id.clone(), linkage, track.revived, status_changed, title_changed, file_changed)
    };
    let row = if status_changed && is_ended_task_status(status) {
        end_shell(state, &task_id, TaskEndSource::Cli);
        let end = match status {
            RuntimeTaskStatus::Completed => RuntimeTaskCompletedStatus::Completed,
            RuntimeTaskStatus::Failed => RuntimeTaskCompletedStatus::Failed,
            _ => RuntimeTaskCompletedStatus::Stopped,
        };
        RuntimeEventBody::TaskCompleted(TaskCompletedPayload { linkage, ..TaskCompletedPayload::new(task_id, end) })
    } else if revived {
        // The roster keeps the adapter's end, which a status would reopen: a report that it runs only re-arms the shell's liveness, and a
        // resting one says nothing (its watch-loop TTL bounds it).
        let description = linkage.title.clone();
        if status_changed && status != RuntimeTaskStatus::Idle {
            let description = description.unwrap_or_default();
            RuntimeEventBody::TaskProgress(TaskProgressPayload { linkage, task_id, description, ..Default::default() })
        } else if !title_changed && !file_changed {
            return Vec::new();
        } else {
            RuntimeEventBody::TaskUpdated(TaskUpdatedPayload { linkage, task_id, description, ..Default::default() })
        }
    } else {
        RuntimeEventBody::TaskUpdated(TaskUpdatedPayload {
            task_id,
            status: status_changed.then_some(status),
            description: linkage.title.clone().filter(|_| title_changed),
            linkage,
            ..Default::default()
        })
    };
    vec![event(state, row, turn_id.as_deref(), Some(raw))]
}

/// What a first sighting knows of a shell or a monitor.
struct NewBackgroundTask {
    task_id: String,
    command: String,
    task_type: BackgroundTaskType,
    scope: TaskScope,
    status: RuntimeTaskStatus,
    description: Option<String>,
    tool_use_id: Option<String>,
    output_file: Option<String>,
    pid: Option<i64>,
}

/// Track a new shell or monitor and emit its start.
fn start_background_task(state: &GrokNormalizerState, fields: NewBackgroundTask, raw: &RuntimeEventRaw) -> Vec<RuntimeEvent> {
    let NewBackgroundTask { task_id, command, task_type, scope, status, description, tool_use_id, output_file, pid } = fields;
    let turn_id = (state.deps.active_turn_id)();
    let track = BackgroundTrack {
        task_id: task_id.clone(),
        command,
        task_type,
        scope,
        description,
        status,
        tool_use_id,
        output_file,
        pid,
        turn_id: turn_id.clone(),
        revived: false,
        last_line: None,
        owner_ended: false,
    };
    let started = shell_started(&track);
    state.tasks.borrow_mut().insert(task_id, Rc::new(RefCell::new(track)));
    vec![event(state, started, turn_id.as_deref(), Some(raw))]
}

/// `_x.ai/task_backgrounded` is the only frame carrying `tool_call_id` AND `task_id` together, so it is the cleanest join between a
/// tool call and the task it started. A monitor's carries `monitor_description` too, and arrives before its call's `Monitor` answer
/// (fixture 20): it starts the monitor. A foreground command the CLI moved to the background is reported here too, its task id being
/// its call's (fixture 16).
pub fn task_backgrounded(
    state: &GrokNormalizerState,
    update: &Map<String, Value>,
    raw: &RuntimeEventRaw,
    scope: &TaskScope,
) -> Vec<RuntimeEvent> {
    let string = |key: &str| update.get(key).and_then(Value::as_str);
    let Some(task_id) = string("task_id").filter(|task_id| !task_id.is_empty()) else { return Vec::new() };
    let tool_use_id = string("tool_call_id");
    // A task a `spawn_subagent` call backgrounded is that subagent, already on the roster, never a shell row of its own. Captured: the CLI
    // sends this frame for shells and monitors only (fixtures 16–23); the join stays for a subagent's id, which shares the task namespace.
    if scope.session == PARENT_SCOPE.session
        && let Some(subagent_task) = subagent_of_background_task(state, task_id, tool_use_id)
    {
        let track = state.subagents.borrow().get(&subagent_task).cloned();
        return match track {
            Some(track) if !track.borrow().live => subagent_report(state, &track, true, raw),
            _ => Vec::new(),
        };
    }
    let Some(command) = string("command") else { return Vec::new() };
    let monitor_description = text_argument(Some(update), "monitor_description");
    let description = text_argument(Some(update), "description").or(monitor_description);
    let output_file = string("output_file");
    let pid = positive_pid(update.get("pid"));
    let existing = state.tasks.borrow().get(task_id).cloned();
    if let Some(existing) = existing {
        let mut existing = existing.borrow_mut();
        if existing.tool_use_id.is_none() {
            existing.tool_use_id = tool_use_id.map(str::to_owned);
        }
        existing.pid = existing.pid.or(pid);
        return Vec::new();
    }
    let fill = ShellReportFill { tool_use_id: tool_use_id.map(str::to_owned), output_file: output_file.map(str::to_owned) };
    if let Some(reported) = shell_report(state, task_id, None, raw, fill) {
        return reported;
    }
    let new = NewBackgroundTask {
        task_id: task_id.to_owned(),
        command: command.to_owned(),
        task_type: if monitor_description.is_none() { BackgroundTaskType::Shell } else { BackgroundTaskType::Monitor },
        scope: scope.clone(),
        status: RuntimeTaskStatus::Running,
        description: description.map(str::to_owned),
        tool_use_id: tool_use_id.map(str::to_owned),
        output_file: output_file.map(str::to_owned),
        pid,
    };
    start_background_task(state, new, raw)
}

/// `_x.ai/task_completed`: a background shell's or monitor's end, in the session that owns it (fixtures 16, 18, 20): the CLI's own end
/// report, with the task's final state in `task_snapshot`, before its session's snapshot lists it ended. Never sent for a subagent.
/// `explicitly_killed` is a kill (`stopped`), else the exit code decides (`0` completed), else a signal is a failure, else completed.
pub fn task_completed(state: &GrokNormalizerState, update: &Map<String, Value>, raw: &RuntimeEventRaw) -> Vec<RuntimeEvent> {
    let Some(end) = task_snapshot_end(update) else {
        let message = "grok: task_completed without a task_snapshot.task_id".to_owned();
        let warning = RuntimeEventBody::RuntimeWarning(RuntimeWarningPayload { message, ..Default::default() });
        return vec![event(state, warning, None, Some(raw))];
    };
    end_background_task(state, &end.task_id, end.status, end.output.as_deref(), raw, end.exit_code)
}

/// The end a `task_completed` update reports.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TaskSnapshotEnd {
    pub task_id: String,
    pub status: RuntimeTaskCompletedStatus,
    pub output: Option<String>,
    pub exit_code: Option<i64>,
}

/// The end a `task_completed` update's `task_snapshot` reports, by [`task_completed`]'s rules, or `None` when it names no task. The
/// history projection reads a replayed one through it too.
pub fn task_snapshot_end(update: &Map<String, Value>) -> Option<TaskSnapshotEnd> {
    let snapshot = as_record(update.get("task_snapshot"))?;
    let task_id = text_argument(Some(snapshot), "task_id")?;
    let exit_code = snapshot.get("exit_code").and_then(rt::json::int);
    let signalled = snapshot.get("signal").and_then(Value::as_str).is_some_and(|signal| !signal.is_empty());
    let status = if snapshot.get("explicitly_killed") == Some(&Value::Bool(true)) {
        RuntimeTaskCompletedStatus::Stopped
    } else {
        match exit_code {
            Some(0) => RuntimeTaskCompletedStatus::Completed,
            Some(_) => RuntimeTaskCompletedStatus::Failed,
            None if signalled => RuntimeTaskCompletedStatus::Failed,
            None => RuntimeTaskCompletedStatus::Completed,
        }
    };
    let output = snapshot.get("output").and_then(Value::as_str).map(str::to_owned);
    Some(TaskSnapshotEnd { task_id: task_id.to_owned(), status, output, exit_code })
}

/// `_x.ai/monitor_event`: one line a monitor's command printed (fixture 20). The monitor's latest line, as a `task.progress`, replaced
/// in place, so a chatty monitor costs one row, re-arming its liveness: a monitor is a watch loop that reports. A monitor the adapter
/// closed that still reports is live again.
pub fn monitor_event(state: &GrokNormalizerState, update: &Map<String, Value>, raw: &RuntimeEventRaw) -> Vec<RuntimeEvent> {
    let Some(task_id) = text_argument(Some(update), "task_id") else { return Vec::new() };
    let track = state.tasks.borrow().get(task_id).cloned();
    let Some(track) = track else {
        return shell_report(state, task_id, Some(RuntimeTaskStatus::Running), raw, ShellReportFill::default()).unwrap_or_default();
    };
    let (row, turn_id) = {
        let mut track = track.borrow_mut();
        if let Some(line) = text_argument(Some(update), "event_text") {
            track.last_line = Some(line.to_owned());
        }
        let status = (!track.revived).then_some(RuntimeTaskStatus::Running);
        (shell_progress(&track, track.last_line.clone(), status), track.turn_id.clone())
    };
    vec![event(state, row, turn_id.as_deref(), Some(raw))]
}

/// The background-task discriminants on a tool call's answer (T3's reader, `XAiBackgroundTasks.ts`, and fixtures 16, 18, 20):
/// `BackgroundTaskStarted` starts a shell; `Monitor`, on a completed `monitor` call, starts a monitor, described by the call's own
/// `description` argument; `TaskOutput` (a `get_command_or_subagent_output` answer) and `KillTask` (a `kill_command_or_subagent`
/// answer) report on tasks already started.
pub fn background_from_tool_call(
    state: &GrokNormalizerState,
    tool_call_id: &str,
    raw_input: Option<&Value>,
    raw_output: Option<&Value>,
    status: Option<&ToolCallStatus>,
    raw: &RuntimeEventRaw,
    scope: &TaskScope,
) -> Vec<RuntimeEvent> {
    let Some(record) = as_record(raw_output) else { return Vec::new() };
    let tag = record.get("type").and_then(Value::as_str);
    if let Some("TaskOutput" | "KillTask") = tag {
        if !is_terminal_tool_status(status) {
            return Vec::new();
        }
        return task_answers(state, record, status == Some(&ToolCallStatus::Completed), raw);
    }
    let answer_raw = || RuntimeEventRaw {
        source: ACP_RAW_SOURCE.into(),
        method: Some("session/update:tool_call_update".to_owned()),
        message_type: None,
        payload: json!({ "toolCallId": tool_call_id, "rawOutput": raw_output }),
    };
    let mut update = Map::new();
    if tag == Some(MONITOR_OUTPUT) {
        let task_id = text_argument(Some(record), "taskId").or_else(|| text_argument(Some(record), "task_id"));
        let Some(task_id) = task_id.filter(|_| status == Some(&ToolCallStatus::Completed)) else { return Vec::new() };
        let input = as_record(raw_input);
        let description = text_argument(input, "description").unwrap_or("Monitor");
        update.insert("task_id".to_owned(), task_id.into());
        update.insert("command".to_owned(), text_argument(input, "command").unwrap_or(description).into());
        update.insert("tool_call_id".to_owned(), tool_call_id.into());
        update.insert("monitor_description".to_owned(), description.into());
        return task_backgrounded(state, &update, &answer_raw(), scope);
    }
    if tag != Some("BackgroundTaskStarted") || status.is_none() {
        return Vec::new();
    }
    let task_id = record.get("task_id").filter(|id| !id.is_null()).or_else(|| record.get("taskId")).and_then(Value::as_str);
    let command = record.get("command").and_then(Value::as_str);
    let (Some(task_id), Some(command)) = (task_id.filter(|task_id| !task_id.is_empty()), command) else { return Vec::new() };
    update.insert("task_id".to_owned(), task_id.into());
    update.insert("command".to_owned(), command.into());
    update.insert("tool_call_id".to_owned(), tool_call_id.into());
    if let Some(summary) = record.get("summary").filter(|summary| summary.is_string()) {
        update.insert("description".to_owned(), summary.clone());
    }
    if let Some(output_file) = record.get("output_file").filter(|output_file| output_file.is_string()) {
        update.insert("output_file".to_owned(), output_file.clone());
    }
    if let Some(pid) = record.get("pid") {
        update.insert("pid".to_owned(), pid.clone());
    }
    task_backgrounded(state, &update, &answer_raw(), scope)
}

/// A poll or kill answer about tasks this session started, T3's reader (`XAiBackgroundTasks.ts` `buildGrokBackgroundTaskEvents`) with one
/// departure: a subagent's entry (`command: "[subagent:<type>] …"`) is read too, by the id its launch reported (T3 skips it). Shapes,
/// captured (fixtures 16, 18, 21): `{type: "TaskOutput", Result}` or `{…, MultiResult: {mode, results, summary}}`, each `{task_id,
/// command, status, exit_code, started, ended, duration_secs, output, …}`; `{type: "KillTask", Result: {task_id, outcome: "killed",
/// message}}` ([`kill_end`]). Answers arrive between turns too: the CLI wakes the parent when a background task finishes.
///
/// - `running` re-arms the task's liveness with a progress row, and ends nothing (its `output` then is the CLI's advice to the model, not
///   output); a finished status ends a live run once, with `output` as a subagent's result (a shell's summary is its first line, as
///   T3's); a completed kill call ends it as [`kill_end`] says.
/// - An id this session never named (an older process's task, a subagent whose id no launch reported) starts nothing: T3 starts a row for
///   it, but after a host restart that would name work the first load already closed.
fn task_answers(
    state: &GrokNormalizerState,
    output: &Map<String, Value>,
    call_completed: bool,
    raw: &RuntimeEventRaw,
) -> Vec<RuntimeEvent> {
    let multi = as_record(output.get("MultiResult")).and_then(|multi| multi.get("results")).and_then(Value::as_array);
    let results: Vec<&Value> = multi.map_or_else(|| output.get("Result").into_iter().collect(), |results| results.iter().collect());
    let kill = output.get("type").and_then(Value::as_str) == Some("KillTask");
    let mut events = Vec::new();
    for value in results {
        let result = as_record(Some(value));
        let (Some(result), Some(id)) = (result, text_argument(result, "task_id")) else { continue };
        if kill {
            if let Some(end) = kill_end(result).filter(|_| call_completed) {
                events.extend(end_background_task(state, id, end, None, raw, None));
            }
            continue;
        }
        let Some(lifecycle) = poll_lifecycle(result.get("status"), result.get("exit_code")) else { continue };
        let Some(end) = lifecycle.end() else {
            events.extend(background_task_running(state, id, raw));
            continue;
        };
        let text = text_argument(Some(result), "output");
        let exit_code = result.get("exit_code").and_then(rt::json::int);
        events.extend(end_background_task(state, id, end, text, raw, exit_code));
    }
    events
}

/// A task an answer names as still running. A live one: one progress row re-arms it, with no status on a revived one, whose roster row
/// keeps the adapter's end. One the adapter closed itself counts live again ([`shell_report`], [`subagent_report`]).
fn background_task_running(state: &GrokNormalizerState, id: &str, raw: &RuntimeEventRaw) -> Vec<RuntimeEvent> {
    let running = |revived: bool| (!revived).then_some(RuntimeTaskStatus::Running);
    let shell = state.tasks.borrow().get(id).cloned();
    if let Some(shell) = shell {
        let (row, turn_id) = {
            let shell = shell.borrow();
            (shell_progress(&shell, None, running(shell.revived)), shell.turn_id.clone())
        };
        return vec![event(state, row, turn_id.as_deref(), Some(raw))];
    }
    // A child whose join still waits is decided before its agent is read.
    let mut decided = join_held_spawn(state, id, HeldSpawnCall::Oldest);
    if !decided.is_empty() {
        decided.extend(background_task_running(state, id, raw));
        return decided;
    }
    let Some(track) = subagent_named(state, id) else {
        return shell_report(state, id, Some(RuntimeTaskStatus::Running), raw, ShellReportFill::default()).unwrap_or_default();
    };
    if !track.borrow().live {
        return subagent_report(state, &track, true, raw);
    }
    let (row, turn_id) = {
        let track = track.borrow();
        let row = TaskProgressPayload {
            linkage: subagent_linkage(&track),
            task_id: track.task_id.clone(),
            description: track.title.clone(),
            status: running(track.revived),
            ..Default::default()
        };
        (RuntimeEventBody::TaskProgress(row), track.turn_id.clone())
    };
    vec![event(state, row, turn_id.as_deref(), Some(raw))]
}

/// A task the CLI reports finished: a live one's end, once: a shell's or monitor's with its output's first line and its exit code, a
/// subagent's with its answer. For one the adapter closed itself, the CLI's end: remembered, with no second row; for one whose end the
/// CLI already reported, nothing.
fn end_background_task(
    state: &GrokNormalizerState,
    id: &str,
    status: RuntimeTaskCompletedStatus,
    output: Option<&str>,
    raw: &RuntimeEventRaw,
    exit_code: Option<i64>,
) -> Vec<RuntimeEvent> {
    let shell = state.tasks.borrow().get(id).cloned();
    if let Some(shell) = shell {
        end_shell(state, id, TaskEndSource::Cli);
        let (row, turn_id) = {
            let shell = shell.borrow();
            // A shell's summary is its output's first line (T3's rule); a monitor's its LAST: its latest event, as its progress row
            // showed while it ran.
            let mut lines = output.unwrap_or_default().split('\n').map(str16::trim).filter(|line| !line.is_empty());
            let summary = if shell.task_type == BackgroundTaskType::Monitor { lines.next_back() } else { lines.next() };
            let row = TaskCompletedPayload {
                linkage: shell_linkage(id, &shell),
                summary: summary.map(str::to_owned),
                exit_code,
                ..TaskCompletedPayload::new(id, status)
            };
            (RuntimeEventBody::TaskCompleted(row), shell.turn_id.clone())
        };
        return vec![event(state, row, turn_id.as_deref(), Some(raw))];
    }
    let mut decided = join_held_spawn(state, id, HeldSpawnCall::Oldest);
    if !decided.is_empty() {
        decided.extend(end_background_task(state, id, status, output, raw, exit_code));
        return decided;
    }
    let Some(track) = subagent_named(state, id) else {
        let reported = match status {
            RuntimeTaskCompletedStatus::Completed => RuntimeTaskStatus::Completed,
            RuntimeTaskCompletedStatus::Failed => RuntimeTaskStatus::Failed,
            RuntimeTaskCompletedStatus::Stopped => RuntimeTaskStatus::Cancelled,
        };
        return shell_report(state, id, Some(reported), raw, ShellReportFill::default()).unwrap_or_default();
    };
    if !track.borrow().live {
        return subagent_report(state, &track, false, raw);
    }
    if let Some(owner) = state.subagent_launches.borrow().get(&track.borrow().owner) {
        owner.settled.set(true);
    }
    close_subagent(state, &track, status, TaskEndSource::Cli, subagent_answer_text(output), Some(raw), None)
}

/// What a shell's or monitor's rows carry, as the snapshot and Stop closers write them; the row's `task_id` is `task_id`, and `title`
/// is always there. Its `agent_id` is its owner's, the subagent whose child session started it, else itself (every Grok task row names
/// an agent; the liveness registry reads an id equal to the task's own as "no owner").
pub fn shell_linkage(task_id: &str, track: &BackgroundTrack) -> TaskAgentLinkage {
    let owner = track.scope.owner.as_deref().filter(|_| !track.owner_ended);
    TaskAgentLinkage {
        task_type: Some(track.task_type.as_str().to_owned()),
        agent_kind: Some(TaskAgentKind::Background),
        agent_id: Some(owner.unwrap_or(task_id).to_owned()),
        title: Some(track.description.as_ref().unwrap_or(&track.command).clone()),
        tool_use_id: track.tool_use_id.clone(),
        ..Default::default()
    }
}

/// `killed` → `cancelled`, `paused` → `idle`, normalised at the adapter.
fn normalize_task_status(status: &str) -> RuntimeTaskStatus {
    match str16::trim(status).to_lowercase().as_str() {
        "pending" => RuntimeTaskStatus::Pending,
        "waiting" => RuntimeTaskStatus::Waiting,
        "paused" | "idle" => RuntimeTaskStatus::Idle,
        "completed" | "success" | "succeeded" => RuntimeTaskStatus::Completed,
        "failed" | "error" => RuntimeTaskStatus::Failed,
        "killed" | "cancelled" | "canceled" => RuntimeTaskStatus::Cancelled,
        "stopped" | "interrupted" => RuntimeTaskStatus::Interrupted,
        // `running`, and any word nobody knows.
        _ => RuntimeTaskStatus::Running,
    }
}

/// A process id as the CLI reports one: a positive integer, else nothing.
fn positive_pid(value: Option<&Value>) -> Option<i64> {
    value.and_then(rt::json::int).filter(|pid| *pid > 0)
}

/// What the normaliser knows of a background task's run, for the host's liveness check: `Running` with the shell's pid when the CLI
/// reported one, `Ended` once its end was written, `Agent` for a subagent's id (no process of its own), `Unknown` for an id it never
/// named.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BackgroundTaskRun {
    Running { pid: Option<i64> },
    Ended,
    Agent,
    Unknown,
}

/// See [`BackgroundTaskRun`]. A subagent before an ended task: a relaunched one shares the id of the run that ended.
pub fn background_task_run(state: &GrokNormalizerState, task_id: &str) -> BackgroundTaskRun {
    if let Some(track) = state.tasks.borrow().get(task_id) {
        let track = track.borrow();
        let rests = is_ended_task_status(track.status) || track.status == RuntimeTaskStatus::Idle;
        return if rests { BackgroundTaskRun::Ended } else { BackgroundTaskRun::Running { pid: track.pid } };
    }
    if state.subagents.borrow().contains_key(task_id) {
        return BackgroundTaskRun::Agent;
    }
    if has_ended(state, task_id) { BackgroundTaskRun::Ended } else { BackgroundTaskRun::Unknown }
}
