//! Port of apps/daemon/src/agent-host/adapters/grok/normalizer-state.ts
//!
//! Grok adapter: the normaliser's shared state, the envelope every row it emits is built with, and the helpers its functions share:
//! the frame readers `text_argument` and `as_record`, and `evict_oldest` for its bounded memories.
//!
//! `GrokNormalizer` (`normalize.rs`) routes the provider's frames; what a frame does to the work the normaliser tracks is a
//! function over this state, one object for all of them, so a subagent's end can close its calls and its shells, and a tool call's
//! answer can end a subagent. What none of these functions touch stays on the class.
use super::background_tasks::{EndedTask, SharedBackgroundTrack};
use super::loops::LoopTrack;
use super::subagents::{ChildSession, HeldSpawn, SharedSubagentTrack, SubagentLaunch};
use super::tool_calls::{FinishedCall, ToolTrack};
use indexmap::IndexMap;
use orq_adapter_grok_1::agent_host::adapters::grok::plan::PlanPathHost;
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    AgentGoal, RuntimeEvent, RuntimeEventBase, RuntimeEventBody, RuntimeEventRaw, RuntimeEventRawSource,
};
use rt::str16;
use serde_json::{Map, Value};
use std::cell::{Cell, RefCell};
use std::hash::Hash;
use std::rc::Rc;

/// The `raw.source` of an ACP frame, for `RuntimeEventRawSource::from`.
pub const ACP_RAW_SOURCE: &str = "acp.jsonrpc";
/// The `raw.source` of an xAI-private frame, for `RuntimeEventRawSource::from`.
pub const XAI_RAW_SOURCE: &str = "acp.grok.extension";

/// One event's id and time.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GrokEventStamp {
    pub event_id: String,
    pub created_at: String,
}

/// What the normaliser is given. Its functions are called with no borrow of the normaliser's state held.
#[derive(Clone)]
pub struct GrokNormalizerDeps {
    pub thread_id: String,
    /// A FRESH stamp per event: two events must never share an `event_id`.
    pub stamp: Rc<dyn Fn() -> GrokEventStamp>,
    pub uuid: Rc<dyn Fn() -> String>,
    /// The turn a live frame belongs to, or `None` between turns.
    pub active_turn_id: Rc<dyn Fn() -> Option<String>>,
    pub plan_host: PlanPathHost,
    /// This launch's nonce: the session passes the first 8 hex digits of its launch id. Loop runs are numbered by the normaliser,
    /// which every launch builds afresh, so their launch ids carry it: a loop a later launch reports again (a CLI restoring it on
    /// `session/load`) opens a run the roster reopens its row for, never a late delivery of the run a deploy ended (`loops.rs`).
    pub launch_nonce: String,
    /// The goal the thread shows (`StartSessionInput.knownGoal`, goals §5.3), so a goal row goes out only for a real change (§6).
    pub known_goal: Option<AgentGoal>,
    /// The clock the goal `progress` throttle reads (goals §6). Default: `Date.now`.
    pub now: Option<Rc<dyn Fn() -> i64>>,
    /// Frames this adapter drops on purpose say why here, never in a warning.
    pub debug: Option<Rc<dyn Fn(&str, Option<&Value>)>>,
}

/// The plan last proposed, and the turn it was proposed on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProposedPlan {
    pub markdown: String,
    pub turn_id: Option<String>,
}

/// What the normaliser's functions share: the work it tracks (tool calls, background tasks, loops, subagents and their child
/// sessions) and the assistant segmentation and plan-mode state around it. One per normaliser ([`create_normalizer_state`]), held
/// by `GrokNormalizer`.
pub struct GrokNormalizerState {
    pub deps: GrokNormalizerDeps,

    /// Assistant-message segmentation state (§4.5).
    pub runtime_id: String,
    pub next_segment_index: Cell<i64>,
    pub active_assistant_item_id: RefCell<Option<String>>,
    /// The `_meta.promptId` of the chunk that opened the active segment, when it named one.
    pub active_assistant_prompt_id: RefCell<Option<String>>,
    pub assistant_updates_open: Cell<bool>,

    /// The live calls. A track is replaced whole by its call's next frame.
    pub tools: RefCell<IndexMap<String, Rc<ToolTrack>>>,
    /// Calls that reached a terminal status, their row type and who ended them, bounded by the finished-call memory limit.
    pub finished_calls: RefCell<IndexMap<String, FinishedCall>>,
    pub tasks: RefCell<IndexMap<String, SharedBackgroundTrack>>,
    /// Background task ids (lower-cased) whose end was written (a shell's, and every id that named an ended subagent run) and who
    /// wrote it, bounded by the ended-task memory limit. A snapshot entry's status may be terminal, so a finished shell can still
    /// be listed, and that listing started it again under its id, put it back in the liveness registry as a watch loop, and ended
    /// it a second time when it dropped out.
    pub ended_tasks: RefCell<IndexMap<String, EndedTask>>,
    /// Scheduled prompts, by scheduler task id; see [`scheduled_task`](super::loops::scheduled_task).
    pub loops: RefCell<IndexMap<String, Rc<RefCell<LoopTrack>>>>,
    /// Roster agents, by task id; see [`subagent_from_tool_call`](super::subagents::subagent_from_tool_call).
    pub subagents: RefCell<IndexMap<String, SharedSubagentTrack>>,
    /// `spawn_subagent` calls, by call id.
    pub subagent_launches: RefCell<IndexMap<String, Rc<SubagentLaunch>>>,
    /// A subagent id (lower-cased) → the roster task it is, for `resume_from`.
    pub subagent_ids: RefCell<IndexMap<String, String>>,
    /// Child sessions (lower-cased id) → the agent they are. Learned from `subagent_spawned`, which precedes every frame of the
    /// child (fixtures 15–23); bounded like the other subagent memories, a live one never forgotten.
    pub children: RefCell<IndexMap<String, Rc<ChildSession>>>,
    /// Child sessions (lower-cased id) whose `subagent_spawned` more than one open launch could explain, held until evidence
    /// decides which ([`HeldSpawn`]). Their frames are still a child's, never the parent's.
    pub held_spawns: RefCell<IndexMap<String, Rc<HeldSpawn>>>,
    /// The turn the latest subagent launch ran in (`TurnTokenUsage.hasSubagents`). A turn id, not a per-turn flag: a steer re-runs
    /// `GrokNormalizer::begin_turn` inside the same turn.
    pub last_subagent_turn_id: RefCell<Option<String>>,

    pub plan_mode_active: Cell<bool>,
    pub last_proposed_plan: RefCell<Option<ProposedPlan>>,

    /// The ACP session's id, lower-cased, never a subagent's: see `learn_subagent_ids` (`subagents.rs`). The session learns it only
    /// from `session/new`'s answer, after the normaliser exists: `GrokNormalizer::bind_session`.
    pub session_id: RefCell<String>,
}

/// The state a new normaliser starts with.
pub fn create_normalizer_state(deps: GrokNormalizerDeps, session_id: &str) -> GrokNormalizerState {
    GrokNormalizerState {
        // Unique per NORMALISER instance, not per session: a `session/load` reuses the session id, and an item id that collided
        // across the restart would merge two different assistant bubbles.
        runtime_id: format!("{session_id}:{}", (deps.uuid)()),
        deps,
        next_segment_index: Cell::new(0),
        active_assistant_item_id: RefCell::default(),
        active_assistant_prompt_id: RefCell::default(),
        assistant_updates_open: Cell::new(false),
        tools: RefCell::default(),
        finished_calls: RefCell::default(),
        tasks: RefCell::default(),
        ended_tasks: RefCell::default(),
        loops: RefCell::default(),
        subagents: RefCell::default(),
        subagent_launches: RefCell::default(),
        subagent_ids: RefCell::default(),
        children: RefCell::default(),
        held_spawns: RefCell::default(),
        last_subagent_turn_id: RefCell::default(),
        plan_mode_active: Cell::new(false),
        last_proposed_plan: RefCell::default(),
        session_id: RefCell::new(session_id.to_lowercase()),
    }
}

/// `{ source, method, payload }`: the frame a row came from.
pub(super) fn raw_frame(source: &str, method: impl Into<String>, payload: Value) -> RuntimeEventRaw {
    RuntimeEventRaw { source: RuntimeEventRawSource::from(source), method: Some(method.into()), message_type: None, payload }
}

/// An event with the shared envelope. `turn_id: None` is the turn live now, if any; for an explicit "no turn" see [`owned_event`].
pub fn event(state: &GrokNormalizerState, body: RuntimeEventBody, turn_id: Option<&str>, raw: Option<&RuntimeEventRaw>) -> RuntimeEvent {
    let stamp = (state.deps.stamp)();
    let base = RuntimeEventBase {
        event_id: stamp.event_id,
        thread_id: state.deps.thread_id.clone(),
        created_at: stamp.created_at,
        turn_id: turn_id.map(str::to_owned).or_else(|| (state.deps.active_turn_id)()),
        raw: raw.cloned(),
        ..Default::default()
    };
    RuntimeEvent::new(base, body)
}

/// [`event`] on the turn live now, naming its item.
pub fn event_with_item(state: &GrokNormalizerState, body: RuntimeEventBody, item_id: &str, raw: Option<&RuntimeEventRaw>) -> RuntimeEvent {
    let mut built = event(state, body, None, raw);
    built.base.item_id = Some(item_id.to_owned());
    built
}

/// A subagent's own row: owned on the envelope (`agent_id`, where ingestion reads a row's author) and stamped with the EXPLICIT turn
/// it rides: `None` is turnless, never "whatever turn is live now".
pub fn owned_event(
    state: &GrokNormalizerState,
    body: RuntimeEventBody,
    agent_id: &str,
    turn_id: Option<&str>,
    item_id: Option<&str>,
    raw: Option<&RuntimeEventRaw>,
) -> RuntimeEvent {
    let stamp = (state.deps.stamp)();
    let base = RuntimeEventBase {
        event_id: stamp.event_id,
        thread_id: state.deps.thread_id.clone(),
        created_at: stamp.created_at,
        turn_id: turn_id.map(str::to_owned),
        item_id: item_id.map(str::to_owned),
        agent_id: Some(agent_id.to_owned()),
        raw: raw.cloned(),
        ..Default::default()
    };
    RuntimeEvent::new(base, body)
}

/// A string field, trimmed; `None` when it is absent, blank or no string.
pub fn text_argument<'a>(record: Option<&'a Map<String, Value>>, key: &str) -> Option<&'a str> {
    let text = str16::trim(record?.get(key)?.as_str()?);
    (!text.is_empty()).then_some(text)
}

/// The value as an object, `None` for anything else.
pub fn as_record(value: Option<&Value>) -> Option<&Map<String, Value>> {
    value?.as_object()
}

/// Drop the oldest entries a map may lose until it is back within `limit`. TS's default `evictable` is `|_| true`; it must not
/// borrow the map being trimmed.
pub fn evict_oldest<K: Hash + Eq, V>(map: &mut IndexMap<K, V>, limit: usize, evictable: impl Fn(&V) -> bool) {
    let mut excess = map.len().saturating_sub(limit);
    if excess == 0 {
        return;
    }
    map.retain(|_, value| {
        let drop = excess > 0 && evictable(value);
        excess -= usize::from(drop);
        !drop
    });
}
