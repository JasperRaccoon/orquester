//! Port of apps/daemon/src/agent-host/adapters/grok/background-tasks.ts
//!
//! Grok adapter: background tasks, the shells and monitors the CLI runs, from the reports that start and end them (`background_tasks`
//! snapshots, `_x.ai/task_backgrounded`, `_x.ai/task_completed`, `_x.ai/monitor_event`) and a tool call's answers about them (T3's
//! reader: a start, a poll, a kill; a poll or a kill may name a subagent too); every end written and by whom, so a finished task
//! never starts again and one the adapter closed counts live again on the CLI's word; and the shells a subagent's end leaves
//! running. `normalize.rs` routes the reports here.
use super::normalizer_state::GrokNormalizerState;
use orq_adapter_grok_1::agent_host::adapters::grok::acp::generated::schema::ToolCallStatus;
use orq_adapter_grok_1::agent_host::adapters::grok::acp::generated::xai::XaiBackgroundTask;
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    RuntimeEvent, RuntimeEventRaw, RuntimeTaskCompletedStatus, RuntimeTaskStatus, TaskAgentLinkage,
};
use serde_json::{Map, Value};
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
    todo!()
}

/// A shell's end was written: its track goes, and who wrote it is remembered, with the track itself when the adapter wrote it, so the
/// CLI's later word can count it live again.
pub fn end_shell(state: &GrokNormalizerState, task_id: &str, by: TaskEndSource) {
    todo!()
}

/// Remember an end, oldest first out. The CLI's word is never replaced by the adapter's.
pub fn remember_ended_task(state: &GrokNormalizerState, id: &str, by: TaskEndSource, shell: Option<SharedBackgroundTrack>) {
    todo!()
}

/// Whether any end of the task was written, by the CLI or by the adapter.
pub fn has_ended(state: &GrokNormalizerState, task_id: &str) -> bool {
    state.ended_tasks.borrow().contains_key(&task_id.to_lowercase())
}

/// The shells and monitors an ended agent's child session started and left running. Stamped with the agent, the liveness registry
/// counted them as covered by its entry, which the agent's end just removed, so a server the subagent left running stopped holding a
/// deploy's drain. From here each names itself, and one row says so, with its own tracked status, so a resting (`idle`) one is not
/// re-armed and a running one counts on its own until its own end. One the CLI revived after an end the adapter wrote gets its own
/// start row again instead: a status would reopen the roster's row, which keeps that end.
pub fn orphan_agent_tasks(state: &GrokNormalizerState, agent_task_id: &str) -> Vec<RuntimeEvent> {
    todo!()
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
    todo!()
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
    todo!()
}

/// `_x.ai/task_completed`: a background shell's or monitor's end, in the session that owns it (fixtures 16, 18, 20): the CLI's own end
/// report, with the task's final state in `task_snapshot`, before its session's snapshot lists it ended. Never sent for a subagent.
/// `explicitly_killed` is a kill (`stopped`), else the exit code decides (`0` completed), else a signal is a failure, else completed.
pub fn task_completed(state: &GrokNormalizerState, update: &Map<String, Value>, raw: &RuntimeEventRaw) -> Vec<RuntimeEvent> {
    todo!()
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
    todo!()
}

/// `_x.ai/monitor_event`: one line a monitor's command printed (fixture 20). The monitor's latest line, as a `task.progress`, replaced
/// in place, so a chatty monitor costs one row, re-arming its liveness: a monitor is a watch loop that reports. A monitor the adapter
/// closed that still reports is live again.
pub fn monitor_event(state: &GrokNormalizerState, update: &Map<String, Value>, raw: &RuntimeEventRaw) -> Vec<RuntimeEvent> {
    todo!()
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
    todo!()
}

/// What a shell's or monitor's rows carry, as the snapshot and Stop closers write them; the row's `task_id` is `task_id`, and `title`
/// is always there. Its `agent_id` is its owner's, the subagent whose child session started it, else itself (every Grok task row names
/// an agent; the liveness registry reads an id equal to the task's own as "no owner").
pub fn shell_linkage(task_id: &str, track: &BackgroundTrack) -> TaskAgentLinkage {
    todo!()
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
    todo!()
}
