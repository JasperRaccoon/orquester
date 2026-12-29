//! Port of apps/daemon/src/agent-host/adapters/grok/subagents.ts
//!
//! Grok adapter: subagents: a roster agent is its `spawn_subagent` call and what the CLI reports of it: `subagent_spawned` (its run's
//! id, which is its child session's), `subagent_progress` (its heartbeat), `subagent_finished` (its end), and a snapshot entry, a poll
//! or a kill answer naming it; a `resume_from` launch starts the same agent again. Its child session ([`ChildSession`]) is the agent's
//! own: `normalize.rs` routes that session's frames to its rows, and the run's end closes what it left open.
use super::background_tasks::{
    PollLifecycle, TaskEndSource, has_ended, is_ended_task_status, orphan_agent_tasks, poll_lifecycle, remember_ended_task,
};
use super::normalizer_state::{GrokNormalizerState, as_record, event, evict_oldest, text_argument};
use super::segments::close_child_segments;
use super::tool_calls::{fail_tool, is_terminal_tool_status};
use indexmap::IndexSet;
use orq_adapter_grok_1::agent_host::adapters::grok::acp::generated::schema::{ToolCallStatus, ToolCallUpdate};
use orq_adapter_grok_1::agent_host::adapters::grok::tool_output::tool_content_text;
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    RuntimeEvent, RuntimeEventBody, RuntimeEventRaw, RuntimeTaskCompletedStatus, RuntimeTaskStatus, RuntimeTaskUsage,
    RuntimeWarningPayload, TaskAgentLinkage, TaskCompletedPayload, TaskProgressPayload, TaskStartedPayload, TaskUpdatedPayload,
};
use rt::str16;
use serde_json::{Map, Value};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// An open text segment or reasoning block of a child's, and the turn it rides.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChildSegment {
    pub item_id: String,
    pub turn_id: Option<String>,
}

/// One subagent's child session (`subagent_spawned.child_session_id`, which is also its `subagent_id`). Its frames reach this client
/// under its own `sessionId` (the child's thinking, words, tool calls, background tasks, turn ends and hooks, fixture 15) and they are
/// that agent's own rows, never the parent's state.
#[derive(Debug)]
pub struct ChildSession {
    pub session_id: String,
    /// The roster task (agent) the session is: every row it produces is owned by it. A resume is a NEW child session of the SAME task
    /// (fixture 17), so a segment's item id names the session as well: ingestion derives a message's id from its item's, and one keyed
    /// by the task alone appended the resumed run's words to the first run's settled message, in the log.
    pub task_id: String,
    /// The open assistant text segment.
    pub text: RefCell<Option<ChildSegment>>,
    /// The open reasoning block.
    pub reasoning: RefCell<Option<ChildSegment>>,
    pub next_segment: Cell<i64>,
}

/// One roster agent `spawn_subagent` launched, keyed by its task id.
#[derive(Clone, Debug)]
pub struct SubagentTrack {
    pub task_id: String,
    /// The call that launched the latest run, named on every row as `toolUseId`.
    pub tool_use_id: String,
    /// The call that opened the run in progress, whose kind decides how it ends.
    pub owner: String,
    pub title: String,
    pub description: String,
    pub role: Option<String>,
    pub live: bool,
    /// The run in progress goes on without its call: launched `background`, or a foreground run the CLI moved to the background (its
    /// answer was not the completion tag) or whose call its turn cut. Said once, on the row that made it so.
    pub backgrounded: bool,
    /// The turn the run started in, for the rows that close it after that turn.
    pub turn_id: Option<String>,
    /// A `background_tasks` snapshot listed it (see [`fold_background_tasks`](super::background_tasks::fold_background_tasks)).
    pub listed: bool,
    /// Who wrote the latest run's end, while it is not live.
    pub ended_by: Option<TaskEndSource>,
    /// The model `subagent_spawned` named, carried on the agent's later rows.
    pub model: Option<String>,
    /// Live again on the CLI's word after an end the adapter wrote itself: the roster keeps that end, so no row of this run names a
    /// status that would reopen it.
    pub revived: bool,
}

/// A track as the state's map holds it: one object, changed in place.
pub type SharedSubagentTrack = Rc<RefCell<SubagentTrack>>;

/// One `spawn_subagent` call, keyed by its call id. The same launch is the same `Rc`.
#[derive(Debug)]
pub struct SubagentLaunch {
    pub task_id: String,
    /// The call's own `description` argument, for joining its `subagent_spawned`.
    pub description: Option<String>,
    /// The call's `prompt` argument, verbatim: its child's session echoes it as its first `user_message_chunk`, which tells two launches
    /// of one description apart ([`child_prompt_chunk`]).
    pub prompt: Option<String>,
    /// The call's `subagent_type`, which its `subagent_spawned` repeats.
    pub subagent_type: Option<String>,
    /// The call's `capability_mode`, repeated the same way.
    pub capability_mode: Option<String>,
    /// The call started or reopened the run, so its failure is the run's.
    pub opens_run: bool,
    /// Ids the launch's own input named: never taken for its subagent's.
    pub input_ids: IndexSet<String>,
    /// The call's run went on without it: the call answered (a background launch, or the CLI moved a foreground one to the background)
    /// or its turn cut it. From here only the completion tag ends the run through the call: a failure of the call is the call's own.
    pub detached: Cell<bool>,
    pub settled: Cell<bool>,
    /// A `subagent_spawned` has named this launch's child (see [`subagent_spawned`]).
    pub joined: Cell<bool>,
    /// A Stop cut the call before any `subagent_spawned` named its child, and ended its agent (see [`cut_unspawned_launch`]): the one
    /// ended launch a late `subagent_spawned` still joins: unsupervised, the CLI spawns at once, and its report can trail the cut by
    /// milliseconds. Joined, the child's frames and its end are that agent's, never a second agent's.
    pub cut_before_spawn: Cell<bool>,
    /// The call's answer named its child's id before any `subagent_spawned` joined it: that child is known by id, so a spawn naming
    /// another id never takes this launch by its description, and a child held with it as a candidate is decided without it. A goal
    /// session's calls were answered before their spawns for 14 of 27 (1.0.3, fixtures README observation 58).
    pub reported: Cell<bool>,
}

/// A `subagent_spawned` whose launch is not decided yet: more than one open `spawn_subagent` call could be its (two launches of one
/// description, run in parallel) and nothing the spawn says tells them apart. Joined to the oldest at once, a child that belonged to
/// the newer call was swapped with the other child between their calls' rows for good. The child is held, emitting nothing, until
/// evidence decides it ([`child_prompt_chunk`], a call's answer, a candidate dropping out), or until one of its rows must be routed,
/// when the oldest open candidate takes it ([`join_held_spawn`]).
#[derive(Debug)]
pub struct HeldSpawn {
    pub subagent_id: String,
    pub child_session_id: String,
    /// The `subagent_spawned` update, for the agent of its own it may yet be.
    pub record: Map<String, Value>,
    pub raw: RuntimeEventRaw,
    /// The calls it may be, oldest first.
    pub candidates: RefCell<Vec<String>>,
    /// Its description matched the candidates' own. A spawn whose description matched no open launch may be none of them (the CLI's own
    /// agents: a goal's skeptic, a loop's fire), so no candidate dropping out decides it by elimination before its echo says it may be
    /// the one left.
    pub described: bool,
    /// What the child's session has echoed of its prompt so far.
    pub echo: RefCell<String>,
}

/// The tool that launches a subagent, in the CLI's own tool namespace. Captured (fixtures 15–23): its first frame is titled
/// `spawn_subagent` with the model's arguments as `rawInput` (`description`, `prompt`, `subagent_type`, `background`, `resume_from`) and
/// names itself in `_meta["x.ai/tool"]`; the rewrite that follows is `{variant: "Task", …, run_in_background, task_id: null}`.
pub const SPAWN_SUBAGENT_TOOL: &str = "spawn_subagent";

/// The CLI's own tool namespace.
pub const GROK_TOOL_NAMESPACE: &str = "grok_build";

/// The `rawOutput` tag of a foreground spawn that ran its child to the end: `{type: "SubagentCompleted", output, subagent_id,
/// subagent_type, tool_calls, turns, duration_ms, worktree_path, resume_from_hint}` (fixtures 15, 17), a millisecond after
/// `subagent_finished`. Any other answer (a background launch's `Text`, or a foreground run's the CLI moved to the background, fixture
/// 22) means the run goes on.
const SUBAGENT_COMPLETED_OUTPUT: &str = "SubagentCompleted";

/// How many launches, agents and subagent ids the normaliser remembers for `resume_from`, oldest forgotten first (a live agent never
/// is). A resume of a forgotten id starts a row of its own, the same as after a host restart.
const SUBAGENTS_REMEMBERED: usize = 512;

/// How long a Grok agent counts as live work after the latest row naming it (`livenessTtlMs` on every one of its rows): an hour. A run
/// reports its end and, while it runs, a heartbeat about every ten seconds that re-arms the hour, so the bound is for a run whose
/// reports stop without an end, which would otherwise hold "working", and every code-only deploy's drain, for as long as its chat stays
/// open. Liveness only: the roster keeps the row.
const GROK_AGENT_LIVENESS_TTL_MS: i64 = 60 * 60_000;

/// At most this many ids are taken from one launch's result.
const IDS_PER_LAUNCH: usize = 16;

/// The summary of an agent a Stop ended before the CLI spawned it ([`cut_unspawned_launch`]).
const SUBAGENT_NEVER_STARTED: &str = "Stopped before it started.";

/// A subagent's result as the CLI hands it to the PARENT model: its answer, then `<subagent_meta>…</subagent_meta>` and
/// `<subagent_result>…</subagent_result>` blocks naming its id, counts and how to resume it (fixtures 15–17). The blocks are for the
/// model; the roster's result is the answer alone. `None` when nothing is left.
pub fn subagent_answer_text(text: Option<&str>) -> Option<String> {
    let text = rt::re!(r"<subagent_meta>[\s\S]*?<\/subagent_meta>", "g").replace(text?, "");
    let text = rt::re!(r"<subagent_result>[\s\S]*?<\/subagent_result>", "g").replace(&text, "");
    let answer = str16::trim(&text);
    (!answer.is_empty()).then(|| answer.to_owned())
}

/// A task's usage, off the counters `subagent_progress` / `subagent_finished` carry.
fn subagent_usage(tokens: Option<&Value>, tool_uses: Option<&Value>, duration_ms: Option<&Value>) -> Option<RuntimeTaskUsage> {
    let count = |value: Option<&Value>| value?.as_f64().filter(|count| count.is_finite() && *count >= 0.0).map(|count| count as i64);
    Some(RuntimeTaskUsage {
        total_tokens: count(tokens)?,
        tool_uses: count(tool_uses),
        duration_ms: count(duration_ms),
        ..Default::default()
    })
}

/// A `subagent_finished` status as a run's end. Captured: `completed` (with `output`) and `cancelled` (with `error`, no `output`), every
/// way a run ends short: a kill, a Stop's `session/cancel` and a cut foreground call (fixtures 18, 21, 23), a tool of the child's the
/// user declined (fixture 26) and the runtime's own turn cap (fixture 28). `cancelled` is read as `stopped`, and its `error` is the
/// row's reason. The rest follows the poll vocabulary; a status nobody knows ends the run failed when it carries an `error`, else
/// completed.
pub fn finished_status(status: Option<&Value>, error: Option<&Value>) -> RuntimeTaskCompletedStatus {
    match status.and_then(Value::as_str).map(|status| str16::trim(status).to_lowercase()).as_deref() {
        Some("interrupted" | "aborted") => return RuntimeTaskCompletedStatus::Stopped,
        Some("timed_out" | "timeout") => return RuntimeTaskCompletedStatus::Failed,
        _ => {}
    }
    if let Some(end) = poll_lifecycle(status, None).and_then(PollLifecycle::end) {
        return end;
    }
    let failed = error.and_then(Value::as_str).is_some_and(|error| !str16::trim(error).is_empty());
    if failed { RuntimeTaskCompletedStatus::Failed } else { RuntimeTaskCompletedStatus::Completed }
}

/// The UUIDs a value names, lower-cased. Grok's subagent ids are UUIDv7 ("Subagent id must be a UUIDv7", the CLI's own message).
fn uuids_in(value: Option<&Value>) -> Vec<String> {
    match value {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::String(text)) => uuids_in_text(text),
        Some(value) => uuids_in_text(&rt::json::stringify(value)),
    }
}

fn uuids_in_text(text: &str) -> Vec<String> {
    let pattern = rt::re!("[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}", "gi");
    pattern.match_strs(text).into_iter().map(str::to_lowercase).collect()
}

/// An agent's start row, on `turn_id`, else the turn live now.
fn subagent_started(
    state: &GrokNormalizerState,
    track: &SharedSubagentTrack,
    is_backgrounded: bool,
    prompt: Option<String>,
    turn_id: Option<&str>,
    raw: &RuntimeEventRaw,
) -> RuntimeEvent {
    let started = {
        let track = track.borrow();
        TaskStartedPayload {
            linkage: subagent_linkage(&track),
            task_id: track.task_id.clone(),
            description: Some(track.description.clone()),
            is_backgrounded: Some(is_backgrounded),
            prompt,
        }
    };
    event(state, RuntimeEventBody::TaskStarted(started), turn_id, Some(raw))
}

/// The roster's track of a task.
fn subagent_track(state: &GrokNormalizerState, task_id: &str) -> Option<SharedSubagentTrack> {
    state.subagents.borrow().get(task_id).cloned()
}

/// The launch a call id keys.
fn launch_of(state: &GrokNormalizerState, tool_call_id: &str) -> Option<Rc<SubagentLaunch>> {
    state.subagent_launches.borrow().get(tool_call_id).cloned()
}

/// A `spawn_subagent` call → a roster agent.
///
/// - The call's first frame STARTS the agent: `task.started`, agent-kind (`taskType: "subagent"`), stamped with its own id like every
///   Grok task, launched by the call (`toolUseId`), so the GUI hides the launch row behind the agent's.
/// - `subagent_finished` ends it, once. The call's own answer ends it only when that end never came: a foreground call answered with the
///   completion tag ends the agent with the CLI's `output` as its result; a call that fails before its run goes on fails it.
/// - Any other answer means the run goes on without its call: a `background: true` launch answers at once with the subagent's id
///   (fixture 16), and the CLI moves a foreground run past its await budget to the background (fixture 22). A foreground call its turn
///   cut is NOT one of these: the CLI cancels the child with the turn (fixture 23).
/// - `resume_from` re-launches a completed subagent. The relaunch contract: the SAME task starts again under the NEW call, before any row
///   of the run, so the roster reopens it (`roster.rs`, `task.started`); the task is found by the subagent id the source launch reported;
///   an id no launch reported (a host restart since) names a task of its own.
pub fn subagent_from_tool_call(
    state: &GrokNormalizerState,
    tool_call_id: &str,
    raw_input: Option<&Value>,
    update: &ToolCallUpdate,
    status: Option<&ToolCallStatus>,
    raw: &RuntimeEventRaw,
) -> Vec<RuntimeEvent> {
    let mut events = Vec::new();
    let launch = match launch_of(state, tool_call_id) {
        Some(launch) => launch,
        None => launch_subagent(state, tool_call_id, as_record(raw_input), raw, &mut events),
    };
    if is_terminal_tool_status(status) && !launch.settled.get() {
        launch.settled.set(true);
        let failed = status == Some(&ToolCallStatus::Failed);
        events.extend(settle_subagent_launch(state, tool_call_id, &launch, failed, update, raw));
        // An answer naming a child, or a spawn the user declined, leaves a held child fewer calls it can be.
        decide_held_spawns(state);
    }
    events
}

fn launch_subagent(
    state: &GrokNormalizerState,
    tool_call_id: &str,
    input: Option<&Map<String, Value>>,
    raw: &RuntimeEventRaw,
    events: &mut Vec<RuntimeEvent>,
) -> Rc<SubagentLaunch> {
    let task_id = match text_argument(input, "resume_from") {
        None => tool_call_id.to_owned(),
        Some(source) => state.subagent_ids.borrow().get(&source.to_lowercase()).cloned().unwrap_or_else(|| source.to_owned()),
    };
    let description = text_argument(input, "description");
    let role = text_argument(input, "subagent_type");
    // `background` is the tool's own argument (its documented parameter; the first frame carries the model's arguments as it wrote them).
    let background = input.and_then(|input| input.get("background")) == Some(&Value::Bool(true));
    // What THIS launch asked the agent to do, verbatim (its `prompt` argument, a resume's own on a resume, fixtures 15, 17), for the top
    // of the agent's drill-in. It rides the start of the run it opens alone; the child's `user_message_chunk` repeats it after the
    // start. A launch that opens no run (a `resume_from` of an agent still live, which the CLI refuses: "must be completed") carries none:
    // its words would head the running run with a prompt its agent never received.
    let raw_prompt = input.and_then(|input| input.get("prompt")).and_then(Value::as_str);
    let prompt = raw_prompt.filter(|prompt| !str16::trim(prompt).is_empty());
    let existing = subagent_track(state, &task_id);
    let opens_run = !existing.as_ref().is_some_and(|track| track.borrow().live);
    let active_turn_id = (state.deps.active_turn_id)();
    let track = existing.unwrap_or_else(|| {
        let title = description.or(role).unwrap_or("Subagent").to_owned();
        Rc::new(RefCell::new(SubagentTrack {
            task_id: task_id.clone(),
            tool_use_id: tool_call_id.to_owned(),
            owner: tool_call_id.to_owned(),
            title: title.clone(),
            description: title,
            role: None,
            live: false,
            backgrounded: false,
            turn_id: None,
            listed: false,
            ended_by: None,
            model: None,
            revived: false,
        }))
    });
    {
        let mut track = track.borrow_mut();
        track.tool_use_id = tool_call_id.to_owned();
        // Any launch naming the agent, a resume of a live one included, starts what a snapshot must list anew: a listing of the run before
        // it, dropped from the next snapshot, is no end of this one. Its start names a new call, which reopens the roster's row: the run
        // is no longer one the roster holds ended.
        track.listed = false;
        track.revived = false;
        if opens_run {
            track.owner = tool_call_id.to_owned();
            track.live = true;
            track.backgrounded = background;
            track.turn_id.clone_from(&active_turn_id);
            track.ended_by = None;
            name_by_launch(&mut track, description, role);
        }
    }
    remember_subagent(state, &task_id, &track);

    let launch = Rc::new(SubagentLaunch {
        task_id,
        description: description.map(str::to_owned),
        prompt: raw_prompt.filter(|prompt| !prompt.is_empty()).map(str::to_owned),
        subagent_type: role.map(str::to_owned),
        capability_mode: text_argument(input, "capability_mode").map(str::to_owned),
        opens_run,
        input_ids: input.map(|input| uuids_in_text(&rt::json::stringify(input))).unwrap_or_default().into_iter().collect(),
        detached: Cell::new(false),
        settled: Cell::new(false),
        joined: Cell::new(false),
        cut_before_spawn: Cell::new(false),
        reported: Cell::new(false),
    });
    {
        let mut launches = state.subagent_launches.borrow_mut();
        launches.insert(tool_call_id.to_owned(), launch.clone());
        evict_oldest(&mut launches, SUBAGENTS_REMEMBERED, |_| true);
    }
    *state.last_subagent_turn_id.borrow_mut() = active_turn_id;

    let prompt = prompt.filter(|_| opens_run).map(str::to_owned);
    events.push(subagent_started(state, &track, background, prompt, None, raw));
    launch
}

/// The agent described as a launch (its `description` and `subagent_type`) describes it. A `resume_from` of an agent still live describes
/// it only once the CLI took the resume (its spawn, or an answer that is no failure), because the agent of a refused one never received
/// the request.
fn name_by_launch(track: &mut SubagentTrack, description: Option<&str>, subagent_type: Option<&str>) {
    if let Some(description) = description {
        track.title = description.to_owned();
        track.description = description.to_owned();
    }
    if let Some(role) = subagent_type {
        track.role = Some(role.to_owned());
    }
}

/// The agent as the newest the normaliser remembers.
fn remember_subagent(state: &GrokNormalizerState, task_id: &str, track: &SharedSubagentTrack) {
    let mut subagents = state.subagents.borrow_mut();
    subagents.shift_remove(task_id);
    subagents.insert(task_id.to_owned(), track.clone());
    evict_oldest(&mut subagents, SUBAGENTS_REMEMBERED, |entry| !entry.borrow().live);
}

/// The launch's call reached its end. Only the completion tag ends a run through its call; any other answer sends it on in the background.
/// A failed call fails the run it opened, unless the run had already gone on without it (a cut call's failure is the call's own), and a
/// resume the CLI refused (its source still running) fails the call and never the agent it named. A failed call no `subagent_spawned`
/// joined never had a child: the user declined the spawn's own card (fixture 25, turn 2) or the CLI refused it, so the run it opened ends
/// `stopped`, with the CLI's text: a run cut short, as a run the user declined reads (observation 50), never a failed agent that never
/// existed. A resume answered with the completion tag proves the earlier run over, whatever this adapter had seen of it.
fn settle_subagent_launch(
    state: &GrokNormalizerState,
    tool_call_id: &str,
    launch: &SubagentLaunch,
    failed: bool,
    update: &ToolCallUpdate,
    raw: &RuntimeEventRaw,
) -> Vec<RuntimeEvent> {
    let Some(track) = subagent_track(state, &launch.task_id) else { return Vec::new() };
    let live = track.borrow().live;
    if failed {
        if !launch.opens_run {
            let mut track = track.borrow_mut();
            track.tool_use_id = track.owner.clone();
            return Vec::new();
        }
        if launch.detached.get() || !live {
            return Vec::new();
        }
        let status = if launch.joined.get() { RuntimeTaskCompletedStatus::Failed } else { RuntimeTaskCompletedStatus::Stopped };
        return close_subagent(state, &track, status, TaskEndSource::Cli, tool_content_text(update.content.as_ref()), Some(raw), None);
    }
    if !launch.opens_run {
        name_by_launch(&mut track.borrow_mut(), launch.description.as_deref(), launch.subagent_type.as_deref());
    }
    learn_subagent_ids(state, tool_call_id, launch, update);
    let output = as_record(update.raw_output.as_ref());
    if let Some(output) = output.filter(|output| output.get("type").and_then(Value::as_str) == Some(SUBAGENT_COMPLETED_OUTPUT)) {
        // Normally a no-op: `subagent_finished` arrives a millisecond before this answer and has ended the run already (fixtures 15, 17).
        // The CLI's own `output` is the answer; the call's text adds the `<subagent_meta>` / `<subagent_result>` blocks for the parent
        // model.
        if !live {
            return Vec::new();
        }
        let answer = subagent_answer_text(output.get("output").and_then(Value::as_str))
            .or_else(|| subagent_answer_text(tool_content_text(update.content.as_ref()).as_deref()));
        return close_subagent(state, &track, RuntimeTaskCompletedStatus::Completed, TaskEndSource::Cli, answer, Some(raw), None);
    }
    launch.detached.set(true);
    if live { background_subagent(state, &track, raw) } else { Vec::new() }
}

/// A foreground run that goes on without its call, said once: `task.updated {isBackgrounded: true}` (the roster keeps a live background
/// row in view), naming the turn the run started in.
fn background_subagent(state: &GrokNormalizerState, track: &SharedSubagentTrack, raw: &RuntimeEventRaw) -> Vec<RuntimeEvent> {
    let (updated, turn_id) = {
        let mut track = track.borrow_mut();
        if track.backgrounded {
            return Vec::new();
        }
        track.backgrounded = true;
        let updated = TaskUpdatedPayload {
            linkage: subagent_linkage(&track),
            task_id: track.task_id.clone(),
            is_backgrounded: Some(true),
            ..Default::default()
        };
        (updated, track.turn_id.clone())
    };
    vec![event(state, RuntimeEventBody::TaskUpdated(updated), turn_id.as_deref(), Some(raw))]
}

/// A cut `spawn_subagent` call (`GrokNormalizer::cut_turn_calls`) whose launch no `subagent_spawned` joined: the run it opened never
/// started. Supervised, the CLI asks before it spawns (fixture 25, observation 49), so a Stop while that card is pending cuts the call
/// with no child in existence, no `subagent_finished` to come, and the agent read running on the roster and held a deploy's drain for
/// its hour. It ends here, `stopped`, by the adapter's word. A launch a spawn joined keeps waiting for the CLI's end (fixture 23). One
/// narrow window is known and kept: unsupervised, a `subagent_spawned` trailing the Stop means the child did start: its frames join
/// this ended agent ([`SubagentLaunch::cut_before_spawn`]), and the CLI's `cancelled` end then adds no row.
pub fn cut_unspawned_launch(state: &GrokNormalizerState, tool_call_id: &str) -> Vec<RuntimeEvent> {
    let Some(launch) = launch_of(state, tool_call_id) else { return Vec::new() };
    if launch.joined.get() || launch.settled.get() || launch.detached.get() || !launch.opens_run {
        return Vec::new();
    }
    let Some(track) = subagent_track(state, &launch.task_id) else { return Vec::new() };
    let owned = {
        let track = track.borrow();
        track.live && track.owner == tool_call_id
    };
    if !owned {
        return Vec::new();
    }
    launch.settled.set(true);
    launch.cut_before_spawn.set(true);
    let summary = Some(SUBAGENT_NEVER_STARTED.to_owned());
    close_subagent(state, &track, RuntimeTaskCompletedStatus::Stopped, TaskEndSource::Adapter, summary, None, None)
}

/// `subagent_spawned`, in the parent's session, before any frame of the child (fixtures 15–23). It names the run's `subagent_id`, which
/// IS its child session's id, and, for a resume, the source it continues (`resumed_from`, fixture 17). It names no call. Joined to its
/// launch:
/// - an id a launch already reported is that launch's agent;
/// - a resume is the task its source is;
/// - else the one open `spawn_subagent` launch no spawn has named yet whose description matches (any open launch when none does),
///   narrowed by the `subagent_type` and `capability_mode` the spawn repeats. When more than one remains the join WAITS
///   ([`HeldSpawn`]).
///
/// A spawn no launch explains (the CLI's own: a goal's agents, a `/loop` fire) is an agent of its own, under its subagent id. From here
/// the child session's frames are that agent's own rows. `update` is an `XaiSubagentSpawnedUpdate`, as it came.
pub fn subagent_spawned(state: &GrokNormalizerState, update: &Map<String, Value>, raw: &RuntimeEventRaw) -> Vec<RuntimeEvent> {
    let Some(subagent_id) = text_argument(Some(update), "subagent_id") else {
        let message = "grok: subagent_spawned without a subagent_id".to_owned();
        let warning = RuntimeEventBody::RuntimeWarning(RuntimeWarningPayload { message, ..Default::default() });
        return vec![event(state, warning, None, Some(raw))];
    };
    let child_session_id = text_argument(Some(update), "child_session_id").unwrap_or(subagent_id);
    if held_spawn_named(state, subagent_id).is_some() {
        // A repeated frame of a child whose join still waits.
        return Vec::new();
    }
    let known = |id: &str| state.subagent_ids.borrow().get(&id.to_lowercase()).cloned();
    let mut events = Vec::new();
    let mut task_id = known(subagent_id);
    let mut resumed = false;
    if task_id.is_none()
        && let Some(resumed_from) = text_argument(Some(update), "resumed_from")
    {
        task_id = known(resumed_from);
        resumed = task_id.is_some();
    }
    if task_id.is_none() {
        let (candidates, described) = spawn_candidates(state, update);
        if candidates.len() > 1 {
            let held = Rc::new(HeldSpawn {
                subagent_id: subagent_id.to_owned(),
                child_session_id: child_session_id.to_owned(),
                record: update.clone(),
                raw: raw.clone(),
                candidates: RefCell::new(candidates),
                described,
                echo: RefCell::default(),
            });
            let mut held_spawns = state.held_spawns.borrow_mut();
            held_spawns.insert(child_session_id.to_lowercase(), held);
            evict_oldest(&mut held_spawns, SUBAGENTS_REMEMBERED, |_| true);
            return Vec::new();
        }
        task_id = candidates.first().and_then(|only| launch_of(state, only)).map(|launch| launch.task_id.clone());
    }
    let task_id = task_id.unwrap_or_else(|| {
        events.extend(start_unlaunched_subagent(state, subagent_id, update, raw));
        subagent_id.to_owned()
    });
    if let Some(track) = subagent_track(state, &task_id).filter(|_| resumed) {
        // Before the relaunch: the source may end between the call and its spawn.
        let launch = launch_of(state, &track.borrow().tool_use_id);
        if let Some(launch) = launch.filter(|launch| !launch.opens_run) {
            name_by_launch(&mut track.borrow_mut(), launch.description.as_deref(), launch.subagent_type.as_deref());
        }
        if !is_live(state, &task_id) {
            events.extend(relaunch_resumed_subagent(state, &track, subagent_id, raw));
        }
    }
    bind_child(state, &task_id, subagent_id, child_session_id, update);
    events
}

/// The child is the agent `task_id`: its launch is joined, its ids name the agent, and its session's frames are the agent's own from here.
fn bind_child(state: &GrokNormalizerState, task_id: &str, subagent_id: &str, child_session_id: &str, record: &Map<String, Value>) {
    if let Some(track) = subagent_track(state, task_id) {
        let mut track = track.borrow_mut();
        if let Some(launch) = launch_of(state, &track.tool_use_id) {
            launch.joined.set(true);
        }
        if let Some(model) = text_argument(Some(record), "model") {
            track.model = Some(model.to_owned());
        }
    }
    remember_subagent_id(state, subagent_id, task_id);
    remember_subagent_id(state, child_session_id, task_id);
    let child = ChildSession {
        session_id: child_session_id.to_owned(),
        task_id: task_id.to_owned(),
        text: RefCell::default(),
        reasoning: RefCell::default(),
        next_segment: Cell::new(0),
    };
    let key = child_session_id.to_lowercase();
    let mut children = state.children.borrow_mut();
    children.shift_remove(&key);
    children.insert(key, Rc::new(child));
    evict_oldest(&mut children, SUBAGENTS_REMEMBERED, |child| !is_live(state, &child.task_id));
}

fn is_live(state: &GrokNormalizerState, task_id: &str) -> bool {
    state.subagents.borrow().get(task_id).is_some_and(|track| track.borrow().live)
}

/// A launch a child may still be: no spawn has named it, its answer named no child, and its agent is live, or a Stop cut it before a spawn
/// could name it ([`SubagentLaunch::cut_before_spawn`]). A cut launch stays one with no end: the spawn that trails a cut by the 7–20 ms of
/// observation 37 is plausible and no capture bounds how late it may come. A held child whose echo is not the cut call's prompt rules it
/// out ([`consistent_candidates`]).
fn is_open_launch(state: &GrokNormalizerState, launch: &SubagentLaunch) -> bool {
    !launch.joined.get() && !launch.reported.get() && (is_live(state, &launch.task_id) || launch.cut_before_spawn.get())
}

/// The calls a spawn no id explains may be, oldest first, and whether its description matched them: the open launches of its description,
/// else every open launch no held child is waiting on, narrowed to those whose `subagent_type` and `capability_mode` agree with what the
/// spawn repeats of them, when any do (the 1.0.3 rows repeat both; a side that names none rules nothing out).
fn spawn_candidates(state: &GrokNormalizerState, record: &Map<String, Value>) -> (Vec<String>, bool) {
    let launches = state.subagent_launches.borrow();
    let open: Vec<(&String, &Rc<SubagentLaunch>)> = launches.iter().filter(|(_, launch)| is_open_launch(state, launch)).collect();
    let description = text_argument(Some(record), "description");
    let mut pool = open.clone();
    pool.retain(|(_, launch)| description.is_some() && launch.description.as_deref() == description);
    let described = !pool.is_empty();
    if !described {
        // A spawn of another description takes no call a held child is waiting on: joined at once, those children took them before it did.
        let held_spawns = state.held_spawns.borrow();
        let waited_on: IndexSet<String> = held_spawns.values().flat_map(|held| held.candidates.borrow().clone()).collect();
        pool = open;
        pool.retain(|(tool_call_id, _)| !waited_on.contains(*tool_call_id));
    }
    let agrees = |theirs: Option<&str>, ours: Option<&str>| match (theirs, ours) {
        (Some(theirs), Some(ours)) => theirs.to_lowercase() == ours.to_lowercase(),
        _ => true,
    };
    let subagent_type = text_argument(Some(record), "subagent_type");
    let mode = text_argument(Some(record), "capability_mode");
    let mut fitting = pool.clone();
    fitting.retain(|(_, launch)| agrees(subagent_type, launch.subagent_type.as_deref()) && agrees(mode, launch.capability_mode.as_deref()));
    if !fitting.is_empty() {
        pool = fitting;
    }
    (pool.into_iter().map(|(tool_call_id, _)| tool_call_id.clone()).collect(), described)
}

/// The held spawn a subagent or child-session id names, if its join still waits.
pub fn held_spawn_named(state: &GrokNormalizerState, id: &str) -> Option<Rc<HeldSpawn>> {
    let key = id.to_lowercase();
    let held_spawns = state.held_spawns.borrow();
    held_spawns.get(&key).or_else(|| held_spawns.values().find(|held| held.subagent_id.to_lowercase() == key)).cloned()
}

/// To which call [`join_held_spawn`] decides a held child.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HeldSpawnCall<'a> {
    /// No evidence: the oldest candidate still open that its echo so far does not rule out, the rule before the wait.
    Oldest,
    /// The call evidence named.
    Call(&'a str),
    /// No call at all: its echo ruled every candidate out.
    NoCall,
}

/// Decide a held child now. A child no call takes is an agent of its own, the only case with a row to write (its start). Nothing for an
/// id that names no held child.
pub fn join_held_spawn(state: &GrokNormalizerState, id: &str, call: HeldSpawnCall<'_>) -> Vec<RuntimeEvent> {
    let Some(held) = held_spawn_named(state, id) else { return Vec::new() };
    state.held_spawns.borrow_mut().shift_remove(&held.child_session_id.to_lowercase());
    let chosen = match call {
        HeldSpawnCall::NoCall => None,
        HeldSpawnCall::Call(tool_call_id) => Some(tool_call_id.to_owned()),
        HeldSpawnCall::Oldest => consistent_candidates(state, &held).into_iter().next(),
    };
    if let Some(launch) = chosen.and_then(|chosen| launch_of(state, &chosen)) {
        bind_child(state, &launch.task_id, &held.subagent_id, &held.child_session_id, &held.record);
        // The call it took is no one else's.
        decide_held_spawns(state);
        return Vec::new();
    }
    let events = start_unlaunched_subagent(state, &held.subagent_id, &held.record, &held.raw);
    bind_child(state, &held.subagent_id, &held.subagent_id, &held.child_session_id, &held.record);
    events
}

/// Every held child decided now, the oldest open candidate each ([`join_held_spawn`]).
pub fn join_held_spawns(state: &GrokNormalizerState) -> Vec<RuntimeEvent> {
    let held_spawns: Vec<Rc<HeldSpawn>> = state.held_spawns.borrow().values().cloned().collect();
    held_spawns.iter().flat_map(|held| join_held_spawn(state, &held.subagent_id, HeldSpawnCall::Oldest)).collect()
}

/// The held child's candidates whose launch is open and passes `test`, oldest first.
fn open_candidates(state: &GrokNormalizerState, held: &HeldSpawn, test: impl Fn(&SubagentLaunch) -> bool) -> Vec<String> {
    let mut candidates = held.candidates.borrow().clone();
    candidates.retain(|candidate| launch_of(state, candidate).is_some_and(|launch| is_open_launch(state, &launch) && test(&launch)));
    candidates
}

/// The open candidates a held child's echo so far does not rule out: a call whose prompt begins with the echo, or begins it, or which had
/// no prompt to compare. The echo is the prompt verbatim (fixtures 15–28, the 1.0.3 session), so a call whose prompt neither begins nor
/// extends it cannot be the child's; the second direction is kept as the conservative side. Oldest first.
fn consistent_candidates(state: &GrokNormalizerState, held: &HeldSpawn) -> Vec<String> {
    let echo = held.echo.borrow();
    open_candidates(state, held, |launch| {
        launch.prompt.as_deref().is_none_or(|prompt| prompt.starts_with(echo.as_str()) || echo.starts_with(prompt))
    })
}

/// Every held child that exactly one candidate is left for joins it: the others were taken by another child, named a child of their own in
/// their answer, ended without one (a spawn the user declined), or were ruled out by its echo. A child whose description matched none of
/// its candidates is decided so only once its echo has begun: it may be none of them. Writes nothing.
fn decide_held_spawns(state: &GrokNormalizerState) {
    let held_spawns: Vec<Rc<HeldSpawn>> = state.held_spawns.borrow().values().cloned().collect();
    for held in held_spawns {
        let waits = state.held_spawns.borrow().contains_key(&held.child_session_id.to_lowercase());
        if !waits || (!held.described && held.echo.borrow().is_empty()) {
            continue;
        }
        if let [only] = consistent_candidates(state, &held).as_slice() {
            join_held_spawn(state, &held.subagent_id, HeldSpawnCall::Call(only));
        }
    }
}

/// A held child's session echoing its prompt: the launch's `prompt` argument, verbatim, as the session's first `user_message_chunk`
/// after its hooks. Decided, in this order:
/// - the one candidate whose prompt EQUALS the whole echo so far: since the echo comes as one chunk, a call's whole prompt wins over an
///   older call's longer prompt it merely begins;
/// - the one candidate the echo does not rule out: a prompt streamed in pieces narrows as it comes;
/// - none left: the child is no open call's and starts as an agent of its own, as an unexplained spawn does; the only case with a row to
///   write.
pub fn child_prompt_chunk(state: &GrokNormalizerState, child_session_id: &str, text: &str) -> Vec<RuntimeEvent> {
    let Some(held) = held_spawn_named(state, child_session_id).filter(|_| !text.is_empty()) else { return Vec::new() };
    held.echo.borrow_mut().push_str(text);
    let exact = open_candidates(state, &held, |launch| launch.prompt.as_deref() == Some(held.echo.borrow().as_str()));
    if let [only] = exact.as_slice() {
        return join_held_spawn(state, &held.subagent_id, HeldSpawnCall::Call(only));
    }
    let left = consistent_candidates(state, &held);
    held.candidates.borrow_mut().clone_from(&left);
    match left.as_slice() {
        [] => join_held_spawn(state, &held.subagent_id, HeldSpawnCall::NoCall),
        [only] => join_held_spawn(state, &held.subagent_id, HeldSpawnCall::Call(only)),
        _ => Vec::new(),
    }
}

/// A resume the CLI ran by itself (`subagent_spawned {resumed_from}` with no `spawn_subagent` call of this session's behind it, as a goal's
/// engine resumes a skeptic: 1.0.3 goal sessions, fixtures README observation 58) of an agent whose run had ended: a new run of the SAME
/// task under a new launch id, the resume's own subagent id (the relaunch contract, observation 43), so the roster reopens its row and the
/// run's rows and end are recorded. Left ended, the resumed run's frames joined an ended agent and its answer was read as a late report of
/// the run before it: dropped. A model's resume was already relaunched by its call's first frame, and finds the run live.
fn relaunch_resumed_subagent(
    state: &GrokNormalizerState,
    track: &SharedSubagentTrack,
    subagent_id: &str,
    raw: &RuntimeEventRaw,
) -> Vec<RuntimeEvent> {
    let turn_id = (state.deps.active_turn_id)();
    let task_id = {
        let mut track = track.borrow_mut();
        track.tool_use_id = subagent_id.to_owned();
        track.owner = subagent_id.to_owned();
        track.live = true;
        track.backgrounded = true;
        track.turn_id.clone_from(&turn_id);
        track.ended_by = None;
        track.listed = false;
        track.revived = false;
        track.task_id.clone()
    };
    {
        let mut subagents = state.subagents.borrow_mut();
        subagents.shift_remove(&task_id);
        subagents.insert(task_id, track.clone());
    }
    if turn_id.is_some() {
        state.last_subagent_turn_id.borrow_mut().clone_from(&turn_id);
    }
    vec![subagent_started(state, track, true, None, turn_id.as_deref(), raw)]
}

/// An agent the CLI spawned with no `spawn_subagent` call of this session's: started under its own id, which is also its launch id (the
/// relaunch contract's first start), backgrounded: nothing waits on it.
fn start_unlaunched_subagent(
    state: &GrokNormalizerState,
    subagent_id: &str,
    record: &Map<String, Value>,
    raw: &RuntimeEventRaw,
) -> Vec<RuntimeEvent> {
    // 1.0.3's goal sessions name an explore agent's `role` (fixtures README observation 58); the 1.0.34 captures carry `subagent_type`
    // alone.
    let role = text_argument(Some(record), "role").or_else(|| text_argument(Some(record), "subagent_type"));
    let title = text_argument(Some(record), "description").or(role).unwrap_or("Subagent");
    let turn_id = (state.deps.active_turn_id)();
    let track = Rc::new(RefCell::new(SubagentTrack {
        task_id: subagent_id.to_owned(),
        tool_use_id: subagent_id.to_owned(),
        owner: subagent_id.to_owned(),
        title: title.to_owned(),
        description: title.to_owned(),
        role: role.map(str::to_owned),
        live: true,
        backgrounded: true,
        turn_id: turn_id.clone(),
        listed: false,
        ended_by: None,
        model: text_argument(Some(record), "model").map(str::to_owned),
        revived: false,
    }));
    {
        let mut subagents = state.subagents.borrow_mut();
        subagents.insert(subagent_id.to_owned(), track.clone());
        evict_oldest(&mut subagents, SUBAGENTS_REMEMBERED, |entry| !entry.borrow().live);
    }
    // Spawned while a turn runs (a goal's planner inside the `/goal` prompt) it is that turn's subagent (`TurnTokenUsage.hasSubagents`); a
    // loop's fire between turns counts for none.
    if turn_id.is_some() {
        state.last_subagent_turn_id.borrow_mut().clone_from(&turn_id);
    }
    vec![subagent_started(state, &track, true, None, turn_id.as_deref(), raw)]
}

/// `String(update.subagent_id ?? "")`.
fn reported_id(update: &Map<String, Value>) -> String {
    update.get("subagent_id").filter(|id| !id.is_null()).map(rt::json::string).unwrap_or_default()
}

/// `subagent_progress`: the child's heartbeat, about every ten seconds while it runs, and after each of its tool calls (fixtures 16,
/// 19). One status-less `task.progress` carrying its counters: a heartbeat never names a status, so a late one cannot reopen an ended
/// run, and it re-arms the agent's hour. A heartbeat of a run the adapter closed itself is the CLI saying it still runs
/// ([`subagent_report`]). `update` is an `XaiSubagentProgressUpdate`, as it came.
pub fn subagent_progress(state: &GrokNormalizerState, update: &Map<String, Value>, raw: &RuntimeEventRaw) -> Vec<RuntimeEvent> {
    let id = reported_id(update);
    let mut events = join_held_spawn(state, &id, HeldSpawnCall::Oldest);
    let Some(track) = subagent_named(state, &id) else { return events };
    if !track.borrow().live {
        events.extend(subagent_report(state, &track, true, raw));
        return events;
    }
    let (progress, turn_id) = {
        let track = track.borrow();
        let progress = TaskProgressPayload {
            linkage: subagent_linkage(&track),
            task_id: track.task_id.clone(),
            description: track.title.clone(),
            usage: subagent_usage(update.get("tokens_used"), update.get("tool_call_count"), update.get("duration_ms")),
            ..Default::default()
        };
        (progress, track.turn_id.clone())
    };
    events.push(event(state, RuntimeEventBody::TaskProgress(progress), turn_id.as_deref(), Some(raw)));
    events
}

/// `subagent_finished`: the run's end, foreground or background, whoever ended it (fixtures 15–23). The CLI's end, once: `completed`
/// with its `output` as the agent's result, `cancelled` as `stopped`, a failure with its `error`, and the run's counters as its usage. A
/// run already ended gets nothing more, and one the adapter closed itself (Stop) takes it as the CLI's final word, with no row
/// ([`subagent_report`]). `update` is an `XaiSubagentFinishedUpdate`, as it came.
pub fn subagent_finished(state: &GrokNormalizerState, update: &Map<String, Value>, raw: &RuntimeEventRaw) -> Vec<RuntimeEvent> {
    let id = reported_id(update);
    let mut events = join_held_spawn(state, &id, HeldSpawnCall::Oldest);
    let Some(track) = subagent_named(state, &id) else { return events };
    if !track.borrow().live {
        events.extend(subagent_report(state, &track, false, raw));
        return events;
    }
    if let Some(owner) = launch_of(state, &track.borrow().owner) {
        owner.settled.set(true);
    }
    let status = finished_status(update.get("status"), update.get("error"));
    let answer = subagent_answer_text(update.get("output").and_then(Value::as_str));
    // A run that ended short says why in `error` (a declined tool, a turn cap, a kill), and a `stopped` row without it read as a bare
    // "Stopped" (fixtures 26, 28): the reason is its summary, as a failure's is.
    let summary = match status {
        RuntimeTaskCompletedStatus::Completed => answer,
        _ => text_argument(Some(update), "error").map(str::to_owned).or(answer),
    };
    let usage = subagent_usage(update.get("tokens_used"), update.get("tool_calls"), update.get("duration_ms"));
    events.extend(close_subagent(state, &track, status, TaskEndSource::Cli, summary, Some(raw), usage));
    events
}

/// Remember the subagent id(s) a launch reported, for a later `resume_from`. Read shape-free, the UUIDs in what the call returned: the
/// CLI's subagent ids are UUIDv7, and the result is where the parent model learns the id it later passes to `resume_from` (captured: a
/// background launch's `Text` answer names `subagent_id: <id>`, fixture 16; a foreground result's `SubagentCompleted` output its
/// `subagent_id` and `resume_from_hint`, fixture 15). `subagent_spawned` names it too; whichever comes first is kept.
///
/// The CLI's own `rawOutput` is read first, and the text only when it names none: the text of a foreground result is the subagent's
/// summary, model prose that may quote any id. Never taken: an id the launch's own input named (a prompt quoting another agent's), the
/// session's own id, a live shell's (whose snapshot rows must stay the shell's), and an id an earlier launch reported first. An id naming a
/// child whose join still waits ([`HeldSpawn`]) decides it: that child is this call's. Nothing is taken for a launch a spawn already joined:
/// its child's id was remembered by that join. A join decided by the oldest candidate can be wrong, so an id its answer names may be the
/// OTHER launch's child, and taken here it made one agent of both children (the other launch's agent never started, its child's end was
/// dropped).
fn learn_subagent_ids(state: &GrokNormalizerState, tool_call_id: &str, launch: &SubagentLaunch, update: &ToolCallUpdate) {
    if launch.joined.get() {
        return;
    }
    let usable = |id: &String| {
        !launch.input_ids.contains(id)
            && *id != *state.session_id.borrow()
            && !state.tasks.borrow().contains_key(id)
            && !has_ended(state, id)
            && !state.subagent_ids.borrow().contains_key(id)
    };
    let mut ids = uuids_in(update.raw_output.as_ref());
    ids.retain(usable);
    if ids.is_empty() {
        ids = uuids_in(update.content.as_ref());
        ids.retain(usable);
    }
    for id in ids.iter().take(IDS_PER_LAUNCH) {
        remember_subagent_id(state, id, &launch.task_id);
        launch.reported.set(true);
        // The child it names, held because its call was not decided, is this call's: joined to it, it writes nothing.
        join_held_spawn(state, id, HeldSpawnCall::Call(tool_call_id));
    }
}

fn remember_subagent_id(state: &GrokNormalizerState, id: &str, task_id: &str) {
    let key = id.to_lowercase();
    let mut ids = state.subagent_ids.borrow_mut();
    if ids.contains_key(&key) {
        return;
    }
    ids.insert(key, task_id.to_owned());
    evict_oldest(&mut ids, SUBAGENTS_REMEMBERED, |_| true);
}

/// A subagent run's end was written: who wrote it, on the track, and the ids that named it, so no frame naming one, once its launch is
/// forgotten, becomes a shell. A resumed run is found through its launch first, so this never hides it. The CLI's word is never replaced by
/// the adapter's.
fn remember_ended_subagent(state: &GrokNormalizerState, track: &SharedSubagentTrack, by: TaskEndSource) {
    let (task_id, by) = {
        let mut track = track.borrow_mut();
        let by = if track.ended_by == Some(TaskEndSource::Cli) { TaskEndSource::Cli } else { by };
        track.ended_by = Some(by);
        (track.task_id.clone(), by)
    };
    remember_ended_task(state, &task_id, by, None);
    for (id, named) in state.subagent_ids.borrow().iter() {
        if *named == task_id {
            remember_ended_task(state, id, by, None);
        }
    }
}

/// A CLI report naming a subagent run that is not live, by the shells' rule (`background_tasks.rs`): after an end the adapter wrote
/// itself, a report that it still runs counts it live again and a report of its end is the CLI's, with no row; after the CLI's own end,
/// nothing.
pub fn subagent_report(
    state: &GrokNormalizerState,
    track: &SharedSubagentTrack,
    running: bool,
    raw: &RuntimeEventRaw,
) -> Vec<RuntimeEvent> {
    if track.borrow().ended_by != Some(TaskEndSource::Adapter) {
        return Vec::new();
    }
    if !running {
        remember_ended_subagent(state, track, TaskEndSource::Cli);
        return Vec::new();
    }
    revive_subagent(state, track, raw)
}

/// A subagent run the adapter closed itself that the CLI reports still running (a heartbeat, a poll, a listing): live again, under its own
/// start row re-emitted, naming its own launch, which the roster reads as a late delivery (it keeps the adapter's end) and the liveness
/// registry as live work for the agent's hour, re-armed by further reports. Captured, a Stop's `session/cancel` cancels a background child
/// (fixture 21: `subagent_finished {status: "cancelled"}` 50 ms later), so after a Stop this is the rule for what the CLI did not cancel.
fn revive_subagent(state: &GrokNormalizerState, track: &SharedSubagentTrack, raw: &RuntimeEventRaw) -> Vec<RuntimeEvent> {
    let turn_id = {
        let mut track = track.borrow_mut();
        track.live = true;
        track.revived = true;
        track.ended_by = None;
        track.listed = false;
        track.turn_id.clone()
    };
    vec![subagent_started(state, track, true, None, turn_id.as_deref(), raw)]
}

/// The task a background-task frame's ids name, when they are a subagent's.
pub fn subagent_of_background_task(state: &GrokNormalizerState, task_id: &str, tool_call_id: Option<&str>) -> Option<String> {
    if let Some(tool_call_id) = tool_call_id
        && let Some(launch) = launch_of(state, tool_call_id)
    {
        remember_subagent_id(state, task_id, &launch.task_id);
        // A frame naming both the call and the id is the join's evidence.
        join_held_spawn(state, task_id, HeldSpawnCall::Call(tool_call_id));
        return Some(launch.task_id.clone());
    }
    state.subagent_ids.borrow().get(&task_id.to_lowercase()).cloned()
}

/// What every row naming the agent carries, its liveness TTL included; the row's `task_id` is the track's.
pub fn subagent_linkage(track: &SubagentTrack) -> TaskAgentLinkage {
    TaskAgentLinkage {
        task_type: Some("subagent".to_owned()),
        agent_id: Some(track.task_id.clone()),
        title: Some(track.title.clone()),
        role: track.role.clone(),
        model: track.model.clone(),
        tool_use_id: Some(track.tool_use_id.clone()),
        liveness_ttl_ms: Some(GROK_AGENT_LIVENESS_TTL_MS),
        ..Default::default()
    }
}

/// `task.completed` for a live agent, and out of the live set, after what its child session left open: its calls first, then its words
/// and thinking, then the task (calls before tasks, as every adapter's teardown orders them). A run's end is its child session's end.
pub fn close_subagent(
    state: &GrokNormalizerState,
    track: &SharedSubagentTrack,
    status: RuntimeTaskCompletedStatus,
    by: TaskEndSource,
    summary: Option<String>,
    raw: Option<&RuntimeEventRaw>,
    usage: Option<RuntimeTaskUsage>,
) -> Vec<RuntimeEvent> {
    let task_id = {
        let mut track = track.borrow_mut();
        track.live = false;
        track.revived = false;
        track.task_id.clone()
    };
    remember_ended_subagent(state, track, by);
    let mut events = close_agent_work(state, &task_id, "The subagent ended.");
    events.extend(orphan_agent_tasks(state, &task_id));
    let linkage = subagent_linkage(&track.borrow());
    let completed = TaskCompletedPayload { linkage, summary, usage, ..TaskCompletedPayload::new(task_id, status) };
    // The rows that close a run after its turn name the turn it ran in, as a shell's closers do; a foreground end within its own turn is
    // that turn.
    let turn_id = track.borrow().turn_id.clone();
    events.push(event(state, RuntimeEventBody::TaskCompleted(completed), turn_id.as_deref(), raw));
    events
}

/// What an agent's child session left open when its run ended: its calls, failed with `reason`, each on its own turn, under its owner, and
/// then its open words and thinking.
fn close_agent_work(state: &GrokNormalizerState, task_id: &str, reason: &str) -> Vec<RuntimeEvent> {
    let mut events = Vec::new();
    let tools: Vec<_> = state.tools.borrow().iter().map(|(id, track)| (id.clone(), track.clone())).collect();
    for (tool_call_id, track) in tools {
        if track.owned.as_ref().is_some_and(|owned| owned.agent_id == task_id) {
            events.extend(fail_tool(state, &tool_call_id, &track, reason));
        }
    }
    let children: Vec<Rc<ChildSession>> = state.children.borrow().values().cloned().collect();
    for child in children {
        if child.task_id == task_id {
            events.extend(close_child_segments(state, &child, None));
        }
    }
    events
}

/// A snapshot entry of a subagent's: its terminal status ends the agent.
pub fn subagent_from_snapshot(
    state: &GrokNormalizerState,
    task_id: &str,
    status: RuntimeTaskStatus,
    raw: &RuntimeEventRaw,
) -> Vec<RuntimeEvent> {
    let Some(track) = subagent_track(state, task_id) else { return Vec::new() };
    if !track.borrow().live {
        if status == RuntimeTaskStatus::Idle {
            return Vec::new();
        }
        let events = subagent_report(state, &track, !is_ended_task_status(status), raw);
        let mut track = track.borrow_mut();
        track.listed = track.listed || track.live;
        return events;
    }
    track.borrow_mut().listed = true;
    let end = match status {
        RuntimeTaskStatus::Completed => RuntimeTaskCompletedStatus::Completed,
        RuntimeTaskStatus::Failed => RuntimeTaskCompletedStatus::Failed,
        RuntimeTaskStatus::Cancelled | RuntimeTaskStatus::Interrupted => RuntimeTaskCompletedStatus::Stopped,
        _ => return Vec::new(),
    };
    close_subagent(state, &track, end, TaskEndSource::Cli, None, Some(raw), None)
}

/// The agent an answer's id names, through the ids its launches reported.
pub fn subagent_named(state: &GrokNormalizerState, id: &str) -> Option<SharedSubagentTrack> {
    let task_id = state.subagent_ids.borrow().get(&id.to_lowercase()).cloned()?;
    state.subagents.borrow().get(&task_id).cloned()
}
