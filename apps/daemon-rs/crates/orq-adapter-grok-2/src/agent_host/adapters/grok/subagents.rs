//! Port of apps/daemon/src/agent-host/adapters/grok/subagents.ts
//!
//! Grok adapter: subagents: a roster agent is its `spawn_subagent` call and what the CLI reports of it: `subagent_spawned` (its run's
//! id, which is its child session's), `subagent_progress` (its heartbeat), `subagent_finished` (its end), and a snapshot entry, a poll
//! or a kill answer naming it; a `resume_from` launch starts the same agent again. Its child session ([`ChildSession`]) is the agent's
//! own: `normalize.rs` routes that session's frames to its rows, and the run's end closes what it left open.
use super::background_tasks::TaskEndSource;
use super::normalizer_state::GrokNormalizerState;
use indexmap::IndexSet;
use orq_adapter_grok_1::agent_host::adapters::grok::acp::generated::schema::{ToolCallStatus, ToolCallUpdate};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    RuntimeEvent, RuntimeEventRaw, RuntimeTaskCompletedStatus, RuntimeTaskStatus, RuntimeTaskUsage, TaskAgentLinkage,
};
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

/// One roster agent `spawn_subagent` launched, keyed by its task id (§7.6).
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
    /// `background: true`: the call answers with the subagent's id at once.
    pub background: bool,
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
    todo!()
}

/// A `subagent_finished` status as a run's end. Captured: `completed` (with `output`) and `cancelled` (with `error`, no `output`), every
/// way a run ends short: a kill, a Stop's `session/cancel` and a cut foreground call (fixtures 18, 21, 23), a tool of the child's the
/// user declined (fixture 26) and the runtime's own turn cap (fixture 28). `cancelled` is read as `stopped`, and its `error` is the
/// row's reason. The rest follows the poll vocabulary; a status nobody knows ends the run failed when it carries an `error`, else
/// completed.
pub fn finished_status(status: Option<&Value>, error: Option<&Value>) -> RuntimeTaskCompletedStatus {
    todo!()
}

/// A `spawn_subagent` call → a roster agent (§7.6).
///
/// - The call's first frame STARTS the agent: `task.started`, agent-kind (`taskType: "subagent"`), stamped with its own id like every
///   Grok task, launched by the call (`toolUseId`), so the GUI hides the launch row behind the agent's.
/// - `subagent_finished` ends it, once. The call's own answer ends it only when that end never came: a foreground call answered with the
///   completion tag ends the agent with the CLI's `output` as its result; a call that fails before its run goes on fails it.
/// - Any other answer means the run goes on without its call: a `background: true` launch answers at once with the subagent's id
///   (fixture 16), and the CLI moves a foreground run past its await budget to the background (fixture 22). A foreground call its turn
///   cut is NOT one of these: the CLI cancels the child with the turn (fixture 23).
/// - `resume_from` re-launches a completed subagent. The relaunch contract (AGENTS.md, "Agent rows must survive resumes and retention",
///   rule 1): the SAME task starts again under the NEW call, before any row of the run, so the roster reopens it; the task is found by
///   the subagent id the source launch reported; an id no launch reported (a host restart since) names a task of its own.
pub fn subagent_from_tool_call(
    state: &GrokNormalizerState,
    tool_call_id: &str,
    raw_input: Option<&Value>,
    update: &ToolCallUpdate,
    status: Option<&ToolCallStatus>,
    raw: &RuntimeEventRaw,
) -> Vec<RuntimeEvent> {
    todo!()
}

/// A cut `spawn_subagent` call (`GrokNormalizer::cut_turn_calls`) whose launch no `subagent_spawned` joined: the run it opened never
/// started. Supervised, the CLI asks before it spawns (fixture 25, observation 49), so a Stop while that card is pending cuts the call
/// with no child in existence, no `subagent_finished` to come, and the agent read running on the roster and held a deploy's drain for
/// its hour. It ends here, `stopped`, by the adapter's word. A launch a spawn joined keeps waiting for the CLI's end (fixture 23). One
/// narrow window is known and kept: unsupervised, a `subagent_spawned` trailing the Stop means the child did start: its frames join
/// this ended agent ([`SubagentLaunch::cut_before_spawn`]), and the CLI's `cancelled` end then adds no row.
pub fn cut_unspawned_launch(state: &GrokNormalizerState, tool_call_id: &str) -> Vec<RuntimeEvent> {
    todo!()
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
    todo!()
}

/// The held spawn a subagent or child-session id names, if its join still waits.
pub fn held_spawn_named(state: &GrokNormalizerState, id: &str) -> Option<Rc<HeldSpawn>> {
    todo!()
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
    todo!()
}

/// Every held child decided now, the oldest open candidate each ([`join_held_spawn`]).
pub fn join_held_spawns(state: &GrokNormalizerState) -> Vec<RuntimeEvent> {
    todo!()
}

/// A held child's session echoing its prompt: the launch's `prompt` argument, verbatim, as the session's first `user_message_chunk`
/// after its hooks. Decided, in this order:
/// - the one candidate whose prompt EQUALS the whole echo so far: since the echo comes as one chunk, a call's whole prompt wins over an
///   older call's longer prompt it merely begins;
/// - the one candidate the echo does not rule out: a prompt streamed in pieces narrows as it comes;
/// - none left: the child is no open call's and starts as an agent of its own, as an unexplained spawn does; the only case with a row to
///   write.
pub fn child_prompt_chunk(state: &GrokNormalizerState, child_session_id: &str, text: &str) -> Vec<RuntimeEvent> {
    todo!()
}

/// `subagent_progress`: the child's heartbeat, about every ten seconds while it runs, and after each of its tool calls (fixtures 16,
/// 19). One status-less `task.progress` carrying its counters: a heartbeat never names a status, so a late one cannot reopen an ended
/// run, and it re-arms the agent's hour. A heartbeat of a run the adapter closed itself is the CLI saying it still runs
/// ([`subagent_report`]). `update` is an `XaiSubagentProgressUpdate`, as it came.
pub fn subagent_progress(state: &GrokNormalizerState, update: &Map<String, Value>, raw: &RuntimeEventRaw) -> Vec<RuntimeEvent> {
    todo!()
}

/// `subagent_finished`: the run's end, foreground or background, whoever ended it (fixtures 15–23). The CLI's end, once: `completed`
/// with its `output` as the agent's result, `cancelled` as `stopped`, a failure with its `error`, and the run's counters as its usage. A
/// run already ended gets nothing more, and one the adapter closed itself (Stop) takes it as the CLI's final word, with no row
/// ([`subagent_report`]). `update` is an `XaiSubagentFinishedUpdate`, as it came.
pub fn subagent_finished(state: &GrokNormalizerState, update: &Map<String, Value>, raw: &RuntimeEventRaw) -> Vec<RuntimeEvent> {
    todo!()
}

/// A CLI report naming a subagent run that is not live, by the shells' rule (`background_tasks.rs`): after an end the adapter wrote
/// itself, a report that it still runs counts it live again and a report of its end is the CLI's, with no row; after the CLI's own end,
/// nothing.
pub fn subagent_report(state: &GrokNormalizerState, track: &SharedSubagentTrack, running: bool, raw: &RuntimeEventRaw) -> Vec<RuntimeEvent> {
    todo!()
}

/// The task a background-task frame's ids name, when they are a subagent's.
pub fn subagent_of_background_task(state: &GrokNormalizerState, task_id: &str, tool_call_id: Option<&str>) -> Option<String> {
    todo!()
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
    todo!()
}

/// A snapshot entry of a subagent's: its terminal status ends the agent.
pub fn subagent_from_snapshot(
    state: &GrokNormalizerState,
    task_id: &str,
    status: RuntimeTaskStatus,
    raw: &RuntimeEventRaw,
) -> Vec<RuntimeEvent> {
    todo!()
}

/// The agent an answer's id names, through the ids its launches reported.
pub fn subagent_named(state: &GrokNormalizerState, id: &str) -> Option<SharedSubagentTrack> {
    let task_id = state.subagent_ids.borrow().get(&id.to_lowercase()).cloned()?;
    state.subagents.borrow().get(&task_id).cloned()
}
