//! Port of apps/daemon/src/agent-host/orchestration/leftover-work.ts
//!
//! Agent host: what a dead process left running, and the rows that close it (spec §3.1 "a running state never outlives its process", §3.3).
//!
//! An adapter settles its own work when its session ends cleanly. A host that is killed (a crash, an OOM, a deploy's hard stop) runs none
//! of that, and the log keeps the requests, calls and tasks that process owned open for good. So the orchestrator appends, on a thread's
//! first load in a host lifetime, the rows its last process never wrote; this module derives them from the fold.
//!
//! Pure: no clock, no ids, no I/O of its own. The caller hands in both.
//!
//! - **Every request the fold shows pending but a message-mode question** is cancelled first, the way the host cancels one itself on a Stop, on
//!   the turn the head says is running (or said, [`LeftoverWorkInput::running_turn_id`]). A message-mode question stays pending: it parked no
//!   request, may outlive its turn by design, and a later user message answers it.
//! - **Every open call** gets a `tool.completed`, `failed`. Item type, title, turn, owner, parent call and data are its latest lifecycle row's:
//!   the turn and the call id are what the GUI collapses a call's rows on, and the owner is its retention class (a closer in another class than
//!   the opener can leave the window first, and the call reads open again). The data rides along because the snapshot read drops every
//!   `tool.updated` a later completion supersedes. **Except a call no row of the window anchors** ([`anchors_call`]): no view shows it, and a
//!   closer would bring it back as a failed row.
//! - **Every task the roster shows active** gets a `task.completed {status: "stopped"}`; `idle` is left alone. It rides its start's turn: a
//!   rewind keeps or drops a row by its turn, so a closer on any other could go with a rewind that keeps the start. Calls come before tasks, so
//!   a background shell's item closes before its task.
//!
//! **A message still `streaming: true` is left as the log has it**: a settle appended here would stretch an old message's span in the thread
//! index to the end of the log, and rows in between would be on no history page. Its readers decide instead (`is_message_streaming`).
//!
//! **A first load also names the launches an older host never wrote** ([`legacy_launch_starts`]).
use indexmap::{IndexMap, IndexSet};
use orq_agent_host_ingestion_1::agent_host::ingestion::activities::task_linkage_activity_fields;
use orq_agent_host_orchestration_2::agent_host::orchestration::events::{
    CancelledRequestInput, CancelledRequestKind, cancelled_request_activity,
};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    ACTIVE_SUBAGENT_STATUSES, AgentAdapterId, CALL_ROW_KINDS, OpenCall, RosterOptions, RuntimeItemStatus, RuntimeSubagent,
    RuntimeSubagentAgentKind, TERMINAL_SUBAGENT_STATUSES, ThreadActivityItem, ThreadActivityTone, ThreadFoldState, UserInputResponseMode,
    anchors_call, command_output_text, fold_subagent_activities, open_work_of,
};
use rt::{json, str16};
use serde_json::{Map, Value};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

/// The detail a call a dead process left open is closed with.
const LEFTOVER_CALL_DETAIL: &str = "Stopped when the agent host restarted.";

const TASK_ROW_KINDS: [&str; 4] = ["task.started", "task.progress", "task.updated", "task.completed"];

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
    let is_closed = |key: &str| input.closed.is_some_and(|closed| closed.contains(key));
    let mut closings = Vec::new();

    // First, as a teardown settles them before anything else; approvals, then questions.
    let approvals = state.pending.approvals.iter().map(|approval| (&approval.request_id, CancelledRequestKind::Approval));
    let questions = state.pending.user_inputs.iter();
    let questions = questions.filter(|question| question.response_mode != Some(UserInputResponseMode::Message));
    let questions = questions.map(|question| (&question.request_id, CancelledRequestKind::Question));
    let turn_id = match input.running_turn_id {
        Some(turn_id) => turn_id,
        None => state.head.as_ref().and_then(|head| head.session.active_turn_id.as_deref()),
    };
    for (request_id, kind) in approvals.chain(questions) {
        let key = format!("request:{request_id}");
        if is_closed(&key) {
            continue;
        }
        let activity = cancelled_request_activity(CancelledRequestInput {
            request_id: request_id.clone(),
            kind,
            turn_id: turn_id.map(str::to_owned),
            created_at: input.now.to_owned(),
        });
        closings.push(LeftoverClosing { key, activity, request_id: Some(request_id.clone()) });
    }

    let anchored = anchored_calls_of(&state.activities);
    for call in open_work_of(&state.activities).calls {
        let key = format!("call:{}", call.tool_use_id);
        if is_closed(&key) || !anchored.contains(call.tool_use_id.as_str()) {
            continue;
        }
        closings.push(LeftoverClosing { key, activity: call_closer(&call, input), request_id: None });
    }

    let mut active = fold_subagent_activities(&state.activities, RosterOptions::default());
    active.retain(|agent| ACTIVE_SUBAGENT_STATUSES.contains(&agent.status));
    if !active.is_empty() {
        let rows = task_rows_of(&state.activities);
        for agent in active {
            let key = format!("task:{}", agent.id);
            // The roster is folded from these very rows, so an active agent has one.
            let Some(task_rows) = rows.get(agent.id.as_str()).filter(|_| !is_closed(&key)) else { continue };
            closings.push(LeftoverClosing { key, activity: task_closer(&agent, task_rows, input), request_id: None });
        }
    }
    closings
}

/// How many stopped tasks the notice names before it counts the rest.
const NOTICE_TASK_NAMES: usize = 8;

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
    let tasks: Vec<StoppedWorkTask> = closings
        .iter()
        .filter_map(|closing| {
            let task_id = closing.key.strip_prefix("task:")?;
            let payload = &closing.activity.payload;
            // A task left running did not stop: its own row says where it runs on.
            if field(payload, "leftRunning") == Some(&Value::Bool(true)) {
                return None;
            }
            let name = non_blank(field(payload, "title")).or_else(|| non_blank(field(payload, "detail"))).unwrap_or(task_id);
            let background = field(payload, "agentKind").and_then(Value::as_str) == Some("background");
            Some(StoppedWorkTask { name: name.to_owned(), background })
        })
        .collect();
    stopped_work_notice(&tasks)
}

/// The notice for background work, each task by name, that stopped with the agent host: a dead process's work the next host closed
/// ([`background_work_stopped_notice`]), or what a host's own teardown stopped. `None` for none.
pub fn stopped_work_notice(tasks: &[StoppedWorkTask]) -> Option<StoppedWorkNotice> {
    if tasks.is_empty() {
        return None;
    }
    let named = tasks.iter().take(NOTICE_TASK_NAMES);
    let named: Vec<String> =
        named.map(|task| format!("{} ({})", task.name, if task.background { "background task" } else { "agent" })).collect();
    let listed = named.join(", ");
    let more = if tasks.len() > NOTICE_TASK_NAMES { format!(", and {} more", tasks.len() - NOTICE_TASK_NAMES) } else { String::new() };
    Some(StoppedWorkNotice {
        summary: if tasks.len() == 1 {
            "Background work stopped with the agent host".to_owned()
        } else {
            format!("{} background tasks stopped with the agent host", tasks.len())
        },
        detail: format!(
            "The agent host stopped while this was still running, and it ended with it: {listed}{more}. Ask the agent to start it again if it is still needed."
        ),
    })
}

/// `value[key]` of an object; a list or anything else has no fields.
fn field<'a>(value: &'a Value, key: &str) -> Option<&'a Value> {
    value.as_object()?.get(key)
}

fn non_blank(value: Option<&Value>) -> Option<&str> {
    value?.as_str().filter(|text| !str16::trim(text).is_empty())
}

/// An id as the fold reads one: any non-empty string, blank or not.
fn present_id(value: Option<&str>) -> Option<&str> {
    value.filter(|id| !id.is_empty())
}

/// The agent that owns a row (its retention class), or `None` for the parent's: the fold's own rule, so a closer lands in exactly the class the
/// fold gives the row it closes.
fn owner_of(activity: &ThreadActivityItem) -> Option<&str> {
    present_id(activity.agent_id.as_deref())
}

/// The calls some row of `activities` anchors ([`anchors_call`]), keyed as `open_work_of` keys them: the non-blank `toolUseId`, as written.
fn anchored_calls_of(activities: &[Rc<ThreadActivityItem>]) -> HashSet<&str> {
    let anchors = activities.iter().filter(|activity| CALL_ROW_KINDS.contains(&activity.activity_kind.as_str()) && anchors_call(activity));
    anchors.filter_map(|activity| non_blank(field(&activity.payload, "toolUseId"))).collect()
}

/// `x !== undefined && x !== null`.
fn has_data(payload: &Value) -> bool {
    field(payload, "data").is_some_and(|data| !data.is_null())
}

fn is_truncated(payload: &Value) -> bool {
    field(payload, "truncated") == Some(&Value::Bool(true))
}

/// The data a call's closer carries, and whether it is marked cut: the latest lifecycle row's, else the opening row's. Ingestion stores a
/// `tool.updated` already slimmed (§5.6, `truncated`), and what that cut means depends on what the data holds. An identity only (Claude's
/// `{command, toolName}`) holds nothing more anywhere: it rides unmarked. An OUTPUT cut to its preview must not pass for the whole output, so
/// the opening row's whole data rides instead, unmarked, and only when no row holds whole data does the cut copy ride, with its `truncated`.
fn closer_data<'a>(latest: &'a Value, opening: &'a Value) -> (Option<&'a Value>, bool) {
    let from_latest = has_data(latest);
    let source = if from_latest { latest } else { opening };
    let data = field(source, "data");
    if !is_truncated(source) || command_output_text(data).is_none() {
        return (data, false);
    }
    if from_latest && has_data(opening) && !is_truncated(opening) {
        return (field(opening, "data"), false);
    }
    (data, true)
}

/// The files a lifecycle row names at its top level: the slimmer's promotion out of its data, which is all a stored update keeps of a patch.
/// `None` when the row names none.
fn changed_files_of(payload: &Value) -> Option<Value> {
    let files: Vec<Value> = field(payload, "changedFiles")?.as_array()?.iter().filter(|file| file.is_string()).cloned().collect();
    (!files.is_empty()).then_some(Value::Array(files))
}

/// `item.completed`'s row, as ingestion writes one, for a call nothing will complete.
fn call_closer(call: &OpenCall, input: LeftoverWorkInput<'_>) -> ThreadActivityItem {
    let latest = &call.latest_lifecycle;
    let (payload, opening) = (&latest.payload, &call.opening.payload);
    let either = |key: &str| non_blank(field(payload, key)).or_else(|| non_blank(field(opening, key)));
    let title = either("title");
    let (data, truncated) = closer_data(payload, opening);
    let owner = owner_of(latest);
    let parent_tool_use_id = present_id(latest.parent_tool_use_id.as_deref())
        .or_else(|| present_id(field(payload, "parentToolUseId").and_then(Value::as_str)));
    let mut row = Map::new();
    let mut set = |key: &str, value: Option<Value>| {
        if let Some(value) = value {
            row.insert(key.to_owned(), value);
        }
    };
    set("itemType", either("itemType").map(Value::from));
    set("toolUseId", Some(call.tool_use_id.as_str().into()));
    set("status", Some("failed".into()));
    set("title", title.map(Value::from));
    set("detail", Some(LEFTOVER_CALL_DETAIL.into()));
    set("data", data.cloned());
    // The one top-level field a stored lifecycle row carries beyond what this row writes itself: a call's files are read there, and the data
    // beside them is `{}` once an update was slimmed.
    set("changedFiles", changed_files_of(payload));
    set("truncated", truncated.then_some(Value::Bool(true)));
    set("agentId", owner.map(Value::from));
    set("parentToolUseId", parent_tool_use_id.map(Value::from));
    ThreadActivityItem {
        id: (input.next_id)(),
        tone: ThreadActivityTone::Tool,
        activity_kind: "tool.completed".to_owned(),
        summary: title.unwrap_or("Tool").to_owned(),
        payload: Value::Object(row),
        turn_id: latest.turn_id.clone(),
        agent_id: owner.map(str::to_owned),
        parent_tool_use_id: parent_tool_use_id.map(str::to_owned),
        status: Some(RuntimeItemStatus::Failed),
        created_at: input.now.to_owned(),
        updated_at: input.now.to_owned(),
        origin: rt::Origin::new(),
    }
}

struct TaskRows<'a> {
    /// The task's first `task.started`: whose window and turn it opened in.
    start: Option<&'a ThreadActivityItem>,
    /// Its newest `task.*` row: the linkage bundle as it now stands.
    latest: &'a ThreadActivityItem,
}

/// The trimmed id the roster keys a task on.
fn task_id_of(activity: &ThreadActivityItem) -> Option<&str> {
    non_blank(field(&activity.payload, "taskId")).map(str16::trim)
}

/// Each task's rows, by the trimmed id the roster keys it on. One pass.
fn task_rows_of(activities: &[Rc<ThreadActivityItem>]) -> HashMap<&str, TaskRows<'_>> {
    let mut rows = HashMap::new();
    for activity in activities.iter().filter(|activity| TASK_ROW_KINDS.contains(&activity.activity_kind.as_str())) {
        let Some(task_id) = task_id_of(activity) else { continue };
        let known = rows.entry(task_id).or_insert(TaskRows { start: None, latest: activity });
        if known.start.is_none() && activity.activity_kind == "task.started" {
            known.start = Some(activity);
        }
        known.latest = activity;
    }
    rows
}

/// A row's linkage bundle, under the roster's own `agentKind` (sticky there: a row that ever named the task an agent made it one). Without the
/// status, which is the new row's own, and the error, which is not what stopped the task.
fn linkage_of(latest: &ThreadActivityItem, agent_kind: RuntimeSubagentAgentKind) -> Map<String, Value> {
    let mut linkage = match &latest.payload {
        Value::Object(payload) => task_linkage_activity_fields(payload),
        _ => task_linkage_activity_fields(&Map::new()),
    };
    json::delete(&mut linkage, "status");
    json::delete(&mut linkage, "error");
    linkage.insert("agentKind".to_owned(), agent_kind.as_str().into());
    linkage
}

/// `task.completed {status: "stopped"}`, as a teardown's `closeLiveTasks` writes it.
fn task_closer(agent: &RuntimeSubagent, rows: &TaskRows<'_>, input: LeftoverWorkInput<'_>) -> ThreadActivityItem {
    // The row that opened the task decides both the window and the turn the stop rides; without one in the window, its latest row does.
    let opener = rows.start.unwrap_or(rows.latest);
    // The rows' own spelling: `open_work_of` keys a task on it untrimmed.
    let task_id = rows.start.and_then(|start| non_blank(field(&start.payload, "taskId")));
    let task_id = task_id.or_else(|| non_blank(field(&rows.latest.payload, "taskId"))).unwrap_or(&agent.id);
    let mut payload = Map::new();
    payload.insert("taskId".to_owned(), task_id.into());
    payload.insert("status".to_owned(), "stopped".into());
    payload.extend(linkage_of(rows.latest, agent.agent_kind));
    // A shell or monitor whose process outlived the one that died.
    if let Some(note) = input.background_left_running_note.filter(|_| agent.agent_kind == RuntimeSubagentAgentKind::Background) {
        payload.insert("summary".to_owned(), note.into());
        payload.insert("leftRunning".to_owned(), true.into());
    }
    ThreadActivityItem {
        id: (input.next_id)(),
        tone: ThreadActivityTone::Info,
        activity_kind: "task.completed".to_owned(),
        summary: "Task stopped".to_owned(),
        payload: Value::Object(payload),
        turn_id: opener.turn_id.clone(),
        agent_id: owner_of(opener).map(str::to_owned),
        parent_tool_use_id: None,
        status: None,
        created_at: input.now.to_owned(),
        updated_at: input.now.to_owned(),
        origin: rt::Origin::new(),
    }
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

// Launch ids an older host never wrote

/// The adapters whose older hosts launched agents with no launch id on their first `task.started`. Claude's starts always name the launching
/// `tool_use_id`.
const LEGACY_LAUNCH_ADAPTERS: [AgentAdapterId; 3] = [AgentAdapterId::Opencode, AgentAdapterId::Codex, AgentAdapterId::Grok];

/// The launch id a first load gives an agent an older host launched with none.
fn legacy_launch_id(task_id: &str) -> String {
    format!("legacy-launch:{task_id}")
}

/// One agent's rows, as [`legacy_launch_starts`] reads them.
struct AgentRows<'a> {
    /// Its first `task.started`: the launch this row stands for, its turn and its owner.
    start: &'a ThreadActivityItem,
    /// Its newest `task.*` row: the linkage bundle as it now stands.
    latest: &'a ThreadActivityItem,
    /// Some `task.started` of it names a launch id, as the roster reads one.
    launched: bool,
}

/// The `task.started` rows that give a settled agent the launch id an older host never wrote on its start. Empty for anything but an
/// OpenCode, Codex or Grok thread (the head's adapter), and once per agent: the row names a launch id, so the next load finds none. Pure:
/// `next_id` is asked once per row. Reads the state's head and activities only.
///
/// The roster reopens a settled agent that has a start only on a start whose `toolUseId` differs from the previous start's, both defined: an
/// agent launched with none reads its first relaunch as a late delivery and stays settled while it works. For every agent the roster reads as
/// one (`agentKind: "agent"`) with a start in the window, none of whose starts names a launch id, and whose own fold is TERMINAL: there the
/// start only records the id. An `idle` agent gets none (any start reopens it), nor does one with no start in the window (the row would create
/// it in the roster, running).
///
/// The row is the agent's launch again: its first start's turn, owner, tone and summary, its newest row's linkage. Its stamps are the roster's
/// own `updated_at` for the agent, written back unchanged: with the load's time, a thread of more than `ROSTER_LIMIT` agents would rank every
/// legacy one newest among the settled rows.
pub fn legacy_launch_starts(state: &ThreadFoldState, next_id: &dyn Fn() -> String) -> Vec<ThreadActivityItem> {
    if !state.head.as_ref().is_some_and(|head| LEGACY_LAUNCH_ADAPTERS.contains(&head.adapter)) {
        return Vec::new();
    }

    // One pass: every row naming a task, by the trimmed id the roster keys it on (the roster folds the kinds it reads, skips the rest).
    let mut tasks = HashMap::<&str, Vec<Rc<ThreadActivityItem>>>::new();
    let mut agents = IndexMap::<&str, AgentRows<'_>>::new();
    for activity in state.activities.iter() {
        let Some(task_id) = task_id_of(activity) else { continue };
        tasks.entry(task_id).or_default().push(activity.clone());
        if !TASK_ROW_KINDS.contains(&activity.activity_kind.as_str()) {
            continue;
        }
        let starts = activity.activity_kind == "task.started";
        let launches = starts && non_blank(field(&activity.payload, "toolUseId")).is_some();
        if let Some(known) = agents.get_mut(task_id) {
            known.latest = activity;
            known.launched |= launches;
        } else if starts {
            agents.insert(task_id, AgentRows { start: activity, latest: activity, launched: launches });
        }
    }

    let mut starts = Vec::new();
    for (task_id, agent) in agents {
        if agent.launched {
            continue;
        }
        // The task's own fold, alone: one task is never capped, and every arm of the roster fold reads its own task only. Its roster row can
        // differ by the cross-task post-passes, neither of which moves a row this function reads.
        let rows = tasks.get(task_id).map(Vec::as_slice).unwrap_or_default();
        let folded = fold_subagent_activities(rows, RosterOptions::default()).into_iter().next();
        let settled = |agent: &Rc<RuntimeSubagent>| {
            agent.agent_kind == RuntimeSubagentAgentKind::Agent && TERMINAL_SUBAGENT_STATUSES.contains(&agent.status)
        };
        let Some(folded) = folded.filter(settled) else { continue };
        let mut payload = Map::new();
        // The rows' own spelling, as a closer writes it.
        payload.insert("taskId".to_owned(), non_blank(field(&agent.start.payload, "taskId")).unwrap_or(task_id).into());
        payload.extend(linkage_of(agent.latest, folded.agent_kind));
        payload.insert("toolUseId".to_owned(), legacy_launch_id(task_id).into());
        starts.push(ThreadActivityItem {
            id: next_id(),
            tone: agent.start.tone,
            activity_kind: "task.started".to_owned(),
            summary: agent.start.summary.clone(),
            payload: Value::Object(payload),
            turn_id: agent.start.turn_id.clone(),
            agent_id: owner_of(agent.start).map(str::to_owned),
            parent_tool_use_id: None,
            status: None,
            created_at: folded.updated_at.clone(),
            updated_at: folded.updated_at.clone(),
            origin: rt::Origin::new(),
        });
    }
    starts
}

#[cfg(test)]
#[path = "leftover_work_test.rs"]
mod leftover_work_test;
