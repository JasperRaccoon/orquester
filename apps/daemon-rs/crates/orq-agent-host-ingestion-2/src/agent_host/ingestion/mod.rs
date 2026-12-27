//! Port of apps/daemon/src/agent-host/ingestion/index.ts
// Ported from T3 Code (MIT): apps/server/src/orchestration/Layers/ProviderRuntimeIngestion.ts
//!
//! Ingestion: the runtime → domain hop (spec §5.1 ingestion rules, §5.6 batching).
//!
//! This is where the §5.1 rules live, so no adapter decides which runtime event becomes a message, an activity, a session transition or
//! nothing at all. It is also the write-side batcher of §5.6: assistant, reasoning and plan deltas buffer per message and flush every 250 ms
//! or 8 KB, whichever first.
//!
//! Batching uses the host timer clock; timestamps and event ids are provided by the orchestration boundary.
//!
//! Invariants:
//! - **it never fails on a provider event.** A malformed frame produces a `runtime.warning` activity and ingestion continues (§10);
//! - **per-thread ordering is total.** Domain events reach `sink` in the order they were produced, one `sink` call at a time per thread;
//! - **a `tool.updated` row is persisted already slimmed** (§5.6), because a streaming update's `data` carries the whole output accumulated
//!   so far.
use self::buffer::{BufferFlush, DeltaBufferSet, DeltaBufferSetOptions};
use indexmap::{IndexMap, IndexSet};
use orq_agent_host_1::agent_host::services::{AppendableDomainEvent, Ingestion, IngestionDrainOptions, LivenessRegistry};
use orq_agent_host_boxes_1::agent_host::adapter::{Clock, IdGen, LogDetail};
use orq_agent_host_ingestion_1::agent_host::ingestion::activities::{RuntimeEventToActivitiesOptions, runtime_event_to_activities};
use orq_agent_host_ingestion_1::agent_host::ingestion::coalesce::{COALESCE_WINDOW_MS, MAX_PENDING_UPDATES, coalesce_tool_updates};
use orq_agent_host_ingestion_1::agent_host::ingestion::message_ids::{
    MessageStreamRole, historical_user_message_id, message_stream_role_of, owned_base_key, proposed_plan_activity_id, proposed_plan_id_from_event,
    reasoning_kind_of_message_id, reasoning_segment_base_key_from_event, segment_base_key_from_event, segment_message_id, tool_output_buffer_key,
};
use orq_agent_host_ingestion_1::agent_host::ingestion::session_status::{
    NextSessionStateInput, is_session_lifecycle_event, next_session_state, same_session_state,
};
use orq_agent_host_ingestion_1::agent_host::ingestion::text_boundary::has_renderable_text;
use orq_agent_host_orchestration_2::agent_host::orchestration::runtime_seams::system_clock;
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    AgentAdapterId, CanonicalItemType, CheckpointStatus, ContentDeltaPayload, DEFAULT_INTERACTION_MODE, DomainEvent, DomainEventBase,
    DomainEventBody, DomainEventMetadata, ItemLifecyclePayload, RuntimeContentStreamKind, RuntimeEvent, RuntimeEventBody, RuntimeTurnState,
    RuntimeUserInputResponseMode, ThreadActivityAppendedPayload, ThreadActivityItem, ThreadActivityTone, ThreadMessageKind, ThreadMessageRole,
    ThreadMessageSentPayload, ThreadMetaUpdatedPayload, ThreadReasoningKind, ThreadSessionSetPayload, ThreadSessionSetTurn, ThreadSessionState,
    ThreadSessionStatus, ThreadTurnDiffCompletedPayload, ThreadTurnStartRequestedPayload, ThreadTurnStartSettled, TurnState, TurnTokenUsage,
    is_historical_runtime_event, slim_activity_payload,
};
use rt::num::{random, to_string_radix};
use rt::promise::after_microtasks;
use rt::time::{Timer, set_timeout};
use rt::{LocalBoxFuture, Promise, Result, str16};
use serde_json::{Value, json};
use std::borrow::Cow;
use std::cell::{Cell, RefCell, RefMut};
use std::collections::{HashMap, HashSet};
use std::rc::{Rc, Weak};

pub mod buffer;
pub mod test_harness;

pub use orq_agent_host_ingestion_1::agent_host::ingestion::coalesce::{project_snapshot_activities, slim_activity_event};

/// What the host knows about a thread that ingestion cannot derive from the event stream alone.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct IngestionThreadContext {
    /// The head's session state, used as the base after a host restart.
    pub session: Option<ThreadSessionState>,
    /// The adapter that produced this thread's frames, stamped into `DomainEventMetadata::adapter_key` (§5.1). Without it a forensic read of
    /// `events.ndjson` can only join against the head's *current* adapter, which a model change may have moved (R5 #17).
    pub adapter: Option<AgentAdapterId>,
    /// True when the user renamed the thread. §5.1: a manual rename is **never** overwritten by `thread.metadata.updated`.
    pub title_manual: bool,
}

/// `{ warn(message, detail?) }`: the part of the host's logger ingestion uses.
pub trait IngestionLogger {
    fn warn(&self, message: &str, detail: Option<LogDetail<'_>>);
}

/// `(thread_id, events)`: where translated domain events go. Called once at a time per thread; a failure is logged, never raised.
pub type IngestionSink = Rc<dyn Fn(&str, Vec<AppendableDomainEvent>) -> LocalBoxFuture<'static, Result<()>>>;
/// `thread_id` → the head's view of the thread. A failure is logged and reads as `None`.
pub type ThreadContextLookup = Rc<dyn Fn(&str) -> Result<Option<IngestionThreadContext>>>;
/// [`IngestionOptions::placeholder_checkpoint`].
pub type PlaceholderCheckpointHook = Rc<dyn Fn(PlaceholderCheckpointInput) -> Result<Option<PlaceholderCheckpoint>>>;
/// [`IngestionOptions::on_account_event`].
pub type AccountEventHook = Rc<dyn Fn(&RuntimeEvent) -> Result<()>>;

/// What [`PlaceholderCheckpointHook`] is asked about.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PlaceholderCheckpointInput {
    pub thread_id: String,
    pub turn_id: String,
    pub event_id: String,
    pub created_at: String,
}

/// What [`PlaceholderCheckpointHook`] answers.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PlaceholderCheckpoint {
    pub turn_count: i64,
}

/// Session-tool secrets (design 2026-10-14 §5 "Secrets", `session-tools/secret-redaction.ts`). Nothing here fails: an implementer that cannot
/// check something fails closed.
pub trait IngestionSecrets {
    /// Every runtime event passes here before anything else reads it, so no value a tool handed the thread reaches a row, a log line or the
    /// index. The same `Rc` when nothing changed.
    fn redact_event(&self, event: Rc<RuntimeEvent>) -> Rc<RuntimeEvent>;
    /// The rows about to be written, streamed text masked after joining; `final_` releases every held tail (the thread's flush). `mint_id`
    /// names a release row. The default, TS's absent method, passes them on.
    fn mask_outgoing(&self, _thread_id: &str, events: Vec<AppendableDomainEvent>, _mint_id: &dyn Fn() -> String, _final_: bool) -> Vec<AppendableDomainEvent> {
        events
    }
    /// Drops a released thread's values.
    fn forget(&self, thread_id: &str);
}

/// What [`create_ingestion`] is built with. [`Self::new`] takes the two required ones.
#[derive(Clone)]
pub struct IngestionOptions {
    /// The store's append, in order, per thread.
    pub sink: IngestionSink,
    /// Fed on every task transition (§3.1 background liveness).
    pub liveness: Rc<dyn LivenessRegistry>,
    /// `None`: the system clock.
    pub clock: Option<Rc<dyn Clock>>,
    /// `None`: `evt_…` ids of the time, a counter and a random suffix.
    pub id_gen: Option<Rc<dyn IdGen>>,
    /// The head's view of a thread (§5.1 title rule, §3.3 restart, §5.1 metadata).
    pub thread_context: Option<ThreadContextLookup>,
    /// §5.4: `turn.diff.updated` produces a **placeholder** checkpoint. The turn count is the checkpoint service's to know, so it is resolved
    /// through this hook; `None` (no git repo, a real checkpoint already exists, the turn is not running) skips the placeholder. A failure is
    /// logged and skips it too.
    pub placeholder_checkpoint: Option<PlaceholderCheckpointHook>,
    /// §5.1: `auth.status` and `account.rate-limits.updated`, the only two events it is called with, are **not thread facts**: they update the
    /// provider snapshot (§6.3). Ingestion writes nothing for them and hands them here. A failure is logged.
    pub on_account_event: Option<AccountEventHook>,
    pub logger: Option<Rc<dyn IngestionLogger>>,
    /// The host's registered session-tool names (design 2026-10-14 §1.5): an MCP call naming one is stamped `data.sessionTool`, the provenance
    /// marker slimming and the UI read. `None`: no session tools, nothing stamped.
    pub session_tool_names: Option<Rc<IndexSet<String>>>,
    pub secrets: Option<Rc<dyn IngestionSecrets>>,
}
impl IngestionOptions {
    /// The required ones, every other absent.
    pub fn new(sink: IngestionSink, liveness: Rc<dyn LivenessRegistry>) -> Self {
        Self {
            sink,
            liveness,
            clock: None,
            id_gen: None,
            thread_context: None,
            placeholder_checkpoint: None,
            on_account_event: None,
            logger: None,
            session_tool_names: None,
            secrets: None,
        }
    }
}

/// [`default_id_gen`].
#[derive(Default)]
struct MintedIds {
    counter: Cell<i64>,
}
impl MintedIds {
    fn mint(&self, prefix: &str) -> String {
        self.counter.set(self.counter.get() + 1);
        let base36 = |n: i64| to_string_radix(n as f64, 36);
        let suffix = to_string_radix(random(), 36);
        format!("{prefix}{}-{}-{}", base36(rt::time::now_ms()), base36(self.counter.get()), str16::slice(&suffix, 2, 10))
    }
}
impl IdGen for MintedIds {
    fn event_id(&self) -> String {
        self.mint("evt_")
    }
    fn message_id(&self, prefix: &str) -> String {
        self.mint(prefix)
    }
    fn uuid(&self) -> String {
        self.mint("")
    }
}

/// Ids when the caller injects none.
fn default_id_gen() -> Rc<dyn IdGen> {
    Rc::new(MintedIds::default())
}

#[derive(Clone)]
struct SegmentState {
    base_key: String,
    next_segment_index: i64,
    active_message_id: Option<String>,
}

/// A turn being REPLAYED from the provider's transcript (E6): the stamp its `turn.started` carried, the first user message it appended and
/// the turn's answer. Its row is written once, already settled, at its `turn.completed`, so what the row needs is accumulated here.
#[derive(Default)]
struct HistoricalTurn {
    started_at: String,
    user_message_id: Option<String>,
    assistant_message_id: Option<String>,
    /// The user texts already replayed in the turn, so an echo is not a second bubble.
    user_texts: HashSet<String>,
}

/// The accumulated proposal markdown, the turn it belongs to and the subagent that streamed it (§5.1 attribution; the completion may arrive
/// without an `agentId`).
#[derive(Clone)]
struct PlanEntry {
    text: String,
    created_at: String,
    turn_id: Option<String>,
    agent_id: Option<String>,
}

/// The item and stream a tool-output buffer belongs to.
#[derive(Clone)]
struct OutputMeta {
    tool_use_id: String,
    stream_kind: RuntimeContentStreamKind,
    turn_id: Option<String>,
    agent_id: Option<String>,
}

struct ThreadData {
    session: ThreadSessionState,
    /// By turn id.
    historical_turns: HashMap<String, HistoricalTurn>,
    /// [`segment_key`] → the open segment.
    segments: IndexMap<String, SegmentState>,
    /// turnId → every message id the turn has opened.
    turn_message_ids: IndexMap<String, IndexSet<String>>,
    /// turnId → the assistant message ids that reached the log WITH TEXT during that live turn. Unlike `projected` it survives
    /// `finalize_message`: a prompt can close a message before its `item.completed` arrives (OpenCode flushes a text part's closing snapshot
    /// after the tool call that follows it), and the completion's `detail` must not then stand in as if nothing had streamed. Dropped with
    /// its turn in `finalize_turn` (Q1 #9).
    turn_delivered_message_ids: HashMap<String, HashSet<String>>,
    /// messageId → the subagent that owns it (§7.6). Every `thread.message-sent` for that message carries it, or the fold files the row
    /// under the parent and the drill-in shows nothing.
    message_agent: HashMap<String, String>,
    /// Message ids whose text already reached the log, so a completion is owed. Scoped to the live turn: `finalize_message` drops each id
    /// as it closes it, and `finalize_turn` sweeps whatever a provider left open (Q1 #9).
    projected: HashSet<String>,
    /// messageId → the turn it belongs to.
    message_turn: IndexMap<String, Option<String>>,
    /// messageId → the last reasoning part index seen (Codex splits traces).
    reasoning_part_index: HashMap<String, i64>,
    /// §7.3 `messageKind`. Codex's `agentMessage` carries a `phase` (`final_answer` vs `commentary`), which the adapter surfaces as the
    /// assistant item's `data.phase` (see [`assistant_phase`]), but the message itself is built from `content.delta`, which has none. So the
    /// phase is remembered per provider item id and stamped onto whichever message that item opened.
    assistant_phase_by_item_id: HashMap<String, ThreadMessageKind>,
    /// messageId → its resolved `ThreadMessageItem::message_kind`.
    message_kind: HashMap<String, ThreadMessageKind>,
    /// By plan id.
    plans: IndexMap<String, PlanEntry>,
    /// taskId → the remembered description, for titling `task.completed`.
    task_titles: HashMap<String, String>,
    /// By tool-output buffer key.
    output_meta: HashMap<String, OutputMeta>,
    outbox: Vec<AppendableDomainEvent>,
    /// `tool.updated` rows waiting for their coalescing window.
    pending_updates: Vec<AppendableDomainEvent>,
}

/// One thread's state. `data` is borrowed for one statement at a time, never while a hook, the clock, the id source or a buffer runs.
struct ThreadState {
    /// Stamped into every event's `metadata.adapterKey` (§5.1).
    adapter: Option<AgentAdapterId>,
    messages: DeltaBufferSet,
    tool_output: DeltaBufferSet,
    /// §5.6: plan deltas buffer like assistant and reasoning text. The proposal row is a single stable id carrying the WHOLE markdown so
    /// far, so this buffer is used only for its 250 ms / 8 KB pacing and its timer: the accumulated text comes from `plans`.
    plan_pacer: DeltaBufferSet,
    data: RefCell<ThreadData>,
    coalesce_timer: RefCell<Option<Timer>>,
    /// Settles when the last sink call queued has finished.
    chain: RefCell<Promise<()>>,
}
impl ThreadState {
    fn data(&self) -> RefMut<'_, ThreadData> {
        self.data.borrow_mut()
    }
    fn chain(&self) -> Promise<()> {
        self.chain.borrow().clone()
    }
}

/// Why and when a segment, message or turn is closed. TS's `{ cause, occurredAt, fallbackText? }`.
#[derive(Clone, Copy)]
struct Close<'a> {
    cause: Option<&'a RuntimeEvent>,
    occurred_at: &'a str,
    /// Stands in for deltas that never arrived.
    fallback_text: Option<&'a str>,
}
impl<'a> Close<'a> {
    const fn new(cause: Option<&'a RuntimeEvent>, occurred_at: &'a str) -> Self {
        Self { cause, occurred_at, fallback_text: None }
    }
}

/// A segment belongs to a turn, a role **and an owner**. A subagent's blocks arrive on the parent's stream, inside the parent's turn: keyed
/// by turn and role alone, an agent's text opened, closed and finalised the PARENT's segments. `None` is the thread's own agent, the parent.
fn segment_key(turn_id: &str, role: MessageStreamRole, agent_id: Option<&str>) -> String {
    format!("{turn_id}\0{}\0{}", role.as_str(), agent_id.unwrap_or(""))
}

/// Every open segment of a turn, whoever owns it, reasoning first.
fn turn_segment_keys(data: &ThreadData, turn_id: &str) -> Vec<String> {
    let prefix = format!("{turn_id}\0");
    let reasoning_prefix = format!("{prefix}reasoning\0");
    let (reasoning, others): (Vec<String>, Vec<String>) =
        data.segments.keys().filter(|key| key.starts_with(&prefix)).cloned().partition(|key| key.starts_with(&reasoning_prefix));
    [reasoning, others].concat()
}

/// The owner an event's message belongs to, or `None` for the parent.
fn owner_of(event: &RuntimeEvent) -> Option<&str> {
    event.agent_id.as_deref().filter(|agent_id| !agent_id.is_empty())
}

/// The text of a replayed message item. `data.text` wins over `detail` because an adapter may elide `detail` for the row label while keeping
/// the whole message in `data`: Claude does exactly that, so reading `detail` would replay a truncated conversation.
fn historical_item_text<'a>(detail: Option<&'a str>, data: Option<&'a Value>) -> Option<&'a str> {
    let text = rt::json::record(data).and_then(|data| data.get("text")?.as_str());
    text.filter(|text| has_renderable_text(Some(text))).or_else(|| detail.filter(|detail| has_renderable_text(Some(detail))))
}

/// [`assistant_phase`]'s answer.
#[derive(Clone, Copy)]
struct AssistantPhase {
    phase: Option<ThreadMessageKind>,
    detail_is_marker: bool,
}

/// An `assistant_message` item's phase, and whether its `detail` is that phase's marker rather than the message text: ONE answer for the
/// live stream, the live completion and the history replay, so the three cannot drift apart.
///
/// The phase is Codex's `agentMessage` phase (`apps/daemon/test/fixtures/codex/README.md` observation 18), read from `data.phase` on every
/// path. Codex's live normaliser sends it there and mirrors it into `detail`; its history projection sends it only there, because a
/// replayed row's `detail` IS the text. Every other producer puts text in `detail` too, so `detail` is the marker only when it names the
/// phase `data.phase` carries.
fn assistant_phase(payload: &ItemLifecyclePayload) -> AssistantPhase {
    let phase = phase_of(rt::json::record(payload.data.as_ref()).and_then(|data| data.get("phase")?.as_str()));
    AssistantPhase { phase, detail_is_marker: phase.is_some() && phase_of(payload.detail.as_deref()) == phase }
}

/// `commentary` or `final_answer`, trimmed and case-insensitive; anything else is none.
fn phase_of(value: Option<&str>) -> Option<ThreadMessageKind> {
    match str16::trim(value?).to_lowercase().as_str() {
        "commentary" => Some(ThreadMessageKind::Commentary),
        "final_answer" => Some(ThreadMessageKind::Answer),
        _ => None,
    }
}

/// The completion's text. A `detail` that IS Codex's phase marker is metadata, not the message body, so it alone is dropped: `data.text` is
/// always text, and it wins where an adapter elides `detail` for the label.
fn assistant_completion_text(payload: &ItemLifecyclePayload) -> Option<&str> {
    let detail = if assistant_phase(payload).detail_is_marker { None } else { payload.detail.as_deref() };
    historical_item_text(detail, payload.data.as_ref())
}

const fn message_role(role: MessageStreamRole) -> ThreadMessageRole {
    match role {
        MessageStreamRole::Assistant => ThreadMessageRole::Assistant,
        MessageStreamRole::Reasoning => ThreadMessageRole::Reasoning,
    }
}

/// The §7.3 badge fields, resolved once so every `thread.message-sent` (the first delta, a later spill and the completion alike) carries
/// them. `reasoning_kind` is read straight off the message id (the stream key is baked into the base key); `message_kind` comes from the
/// provider's message phase, remembered per item id.
fn message_kind_fields(state: &ThreadState, message_id: &str, role: MessageStreamRole) -> (Option<ThreadReasoningKind>, Option<ThreadMessageKind>) {
    match role {
        MessageStreamRole::Reasoning => (reasoning_kind_of_message_id(message_id), None),
        MessageStreamRole::Assistant => (None, Some(state.data().message_kind.get(message_id).copied().unwrap_or(ThreadMessageKind::Answer))),
    }
}

/// Record the phase for a provider item and stamp it onto the message that item opened. The phase can arrive before the first delta
/// (`item.started`) or after the last one (`item.completed`), so both the remembered-by-item map and the already-open message are updated.
fn note_assistant_phase(state: &ThreadState, item_id: &str, phase: ThreadMessageKind, turn_id: Option<&str>, agent_id: Option<&str>) {
    let base_key = owned_base_key(item_id, agent_id);
    let mut data = state.data();
    data.assistant_phase_by_item_id.insert(item_id.to_owned(), phase);
    data.message_kind.insert(segment_message_id(&base_key, 0, MessageStreamRole::Assistant), phase);
    let Some(turn_id) = turn_id else {
        return;
    };
    let active = data
        .segments
        .get(&segment_key(turn_id, MessageStreamRole::Assistant, agent_id))
        .filter(|segment| segment.base_key == base_key)
        .and_then(|segment| segment.active_message_id.clone());
    if let Some(active) = active {
        data.message_kind.insert(active, phase);
    }
}

fn is_tool_updated_event(event: &AppendableDomainEvent) -> bool {
    event.as_activity_appended().is_some_and(|event| event.payload.activity.activity_kind == "tool.updated")
}

fn take_pending_updates(state: &ThreadState) -> Vec<AppendableDomainEvent> {
    let pending = std::mem::take(&mut state.data().pending_updates);
    if pending.is_empty() {
        return pending;
    }
    let activities: Vec<Rc<ThreadActivityItem>> =
        pending.iter().filter_map(DomainEvent::as_activity_appended).map(|event| event.payload.activity.clone()).collect();
    let kept = coalesce_tool_updates(&activities);
    let kept: HashSet<&str> = kept.iter().map(|activity| activity.id.as_str()).collect();
    let survives = |event: &AppendableDomainEvent| {
        event.as_activity_appended().is_some_and(|event| kept.contains(event.payload.activity.id.as_str()))
    };
    pending.into_iter().filter(survives).collect()
}

fn cancel_coalesce_window(state: &ThreadState) {
    if let Some(timer) = state.coalesce_timer.take() {
        timer.clear();
    }
}

// Segments and buffered text

fn remember_message(state: &ThreadState, turn_id: Option<&str>, message_id: &str, agent_id: Option<&str>) {
    let mut data = state.data();
    data.message_turn.insert(message_id.to_owned(), turn_id.map(str::to_owned));
    if let Some(agent_id) = agent_id {
        data.message_agent.insert(message_id.to_owned(), agent_id.to_owned());
    }
    if let Some(turn_id) = turn_id {
        data.turn_message_ids.entry(turn_id.to_owned()).or_default().insert(message_id.to_owned());
    }
}

/// An assistant message of a live turn reached the log with text. Kept past `finalize_message` on purpose: see
/// [`ThreadData::turn_delivered_message_ids`].
fn note_delivered(data: &mut ThreadData, turn_id: Option<&str>, message_id: &str) {
    let Some(turn_id) = turn_id.filter(|_| message_stream_role_of(message_id) == MessageStreamRole::Assistant) else {
        return;
    };
    data.turn_delivered_message_ids.entry(turn_id.to_owned()).or_default().insert(message_id.to_owned());
}

fn forget_message(state: &ThreadState, turn_id: Option<&str>, message_id: &str) {
    let mut data = state.data();
    data.message_turn.shift_remove(message_id);
    data.message_agent.remove(message_id);
    data.projected.remove(message_id);
    data.reasoning_part_index.remove(message_id);
    data.message_kind.remove(message_id);
    let Some(turn_id) = turn_id else {
        return;
    };
    if let Some(ids) = data.turn_message_ids.get_mut(turn_id) {
        ids.shift_remove(message_id);
        if ids.is_empty() {
            data.turn_message_ids.shift_remove(turn_id);
        }
    }
}

fn start_segment(state: &ThreadState, turn_id: &str, base_key: &str, role: MessageStreamRole, agent_id: Option<&str>) -> String {
    let key = segment_key(turn_id, role, agent_id);
    let mut data = state.data();
    let (segment_index, next_segment_index) = match data.segments.get(&key) {
        // Reasoning never resets the index on a new base key: one item can stream a summary and a raw trace, and summary → raw → summary
        // would otherwise reuse the id of the first, finished block.
        Some(existing) if existing.base_key == base_key || role == MessageStreamRole::Reasoning => {
            (existing.next_segment_index, existing.next_segment_index + 1)
        }
        _ => (0, 1),
    };
    let message_id = segment_message_id(base_key, segment_index, role);
    data.segments.insert(key, SegmentState { base_key: base_key.to_owned(), next_segment_index, active_message_id: Some(message_id.clone()) });
    message_id
}

fn active_segment_id(state: &ThreadState, turn_id: &str, role: MessageStreamRole, agent_id: Option<&str>) -> Option<String> {
    state.data().segments.get(&segment_key(turn_id, role, agent_id))?.active_message_id.clone()
}

/// The open segment of a turn, role and owner: its base key and its message.
fn open_segment(state: &ThreadState, turn_id: &str, role: MessageStreamRole, agent_id: Option<&str>) -> Option<(String, String)> {
    let segment = state.data().segments.get(&segment_key(turn_id, role, agent_id)).cloned()?;
    Some((segment.base_key, segment.active_message_id?))
}

/// Accumulate a proposal delta and report whether §5.6's pacing says it is time to publish. The row is replace-by-id, so what gets published
/// is the whole accumulation: the pacer only decides *when*.
fn append_plan(state: &ThreadState, plan_id: &str, delta: &str, created_at: &str, turn_id: Option<&str>, agent_id: Option<&str>) -> bool {
    {
        let mut data = state.data();
        let entry = data.plans.entry(plan_id.to_owned()).or_insert_with(|| PlanEntry {
            text: String::new(),
            created_at: created_at.to_owned(),
            turn_id: None,
            agent_id: None,
        });
        entry.text.push_str(delta);
        entry.turn_id = entry.turn_id.take().or_else(|| turn_id.map(str::to_owned));
        entry.agent_id = entry.agent_id.take().or_else(|| agent_id.map(str::to_owned));
    }
    !state.plan_pacer.append(plan_id, delta, created_at).is_empty()
}

fn clear_thread_state(state: &ThreadState) {
    state.messages.clear();
    state.tool_output.clear();
    state.plan_pacer.clear();
    let mut data = state.data();
    data.segments.clear();
    data.turn_message_ids.clear();
    data.turn_delivered_message_ids.clear();
    data.message_agent.clear();
    data.projected.clear();
    data.message_turn.clear();
    data.reasoning_part_index.clear();
    data.historical_turns.clear();
    data.assistant_phase_by_item_id.clear();
    data.message_kind.clear();
    data.plans.clear();
    data.task_titles.clear();
    data.output_meta.clear();
}

/// [`create_ingestion`]'s closure. Its threads are `Rc`s in one `RefCell` map, each with its own cells: a buffer or coalescing timer holds
/// `Weak`s of this and of its thread, and no borrow is held while `sink`, a hook, the logger, `secrets` or `liveness` runs.
struct HostIngestion {
    me: Weak<HostIngestion>,
    options: IngestionOptions,
    clock: Rc<dyn Clock>,
    ids: Rc<dyn IdGen>,
    threads: RefCell<IndexMap<String, Rc<ThreadState>>>,
}

impl HostIngestion {
    fn warn(&self, message: &str, detail: LogDetail<'_>) {
        if let Some(logger) = &self.options.logger {
            logger.warn(message, Some(detail));
        }
    }

    // Thread state

    fn thread(&self, thread_id: &str) -> Option<Rc<ThreadState>> {
        self.threads.borrow().get(thread_id).cloned()
    }

    fn state_for(&self, thread_id: &str) -> Rc<ThreadState> {
        if let Some(existing) = self.thread(thread_id) {
            return existing;
        }
        let context = self.safe_context(thread_id).unwrap_or_default();
        let state = Rc::new_cyclic(|state: &Weak<ThreadState>| {
            let buffer = |deliver: fn(&HostIngestion, &str, &ThreadState, &BufferFlush)| {
                let (me, state, clock, thread_id) = (self.me.clone(), state.clone(), self.clock.clone(), thread_id.to_owned());
                DeltaBufferSet::new(DeltaBufferSetOptions {
                    now: Rc::new(move || clock.now().get_time() as i64),
                    on_timer_flush: Rc::new(move |flush| {
                        let (Some(me), Some(state)) = (me.upgrade(), state.upgrade()) else {
                            return;
                        };
                        deliver(&me, &thread_id, &state, &flush);
                        me.commit(&thread_id, &state, false).detach();
                    }),
                })
            };
            ThreadState {
                adapter: context.adapter,
                messages: buffer(|me, thread_id, state, flush| me.emit_message_delta(thread_id, state, flush)),
                tool_output: buffer(|me, thread_id, state, flush| me.emit_tool_output(thread_id, state, flush)),
                plan_pacer: buffer(|me, thread_id, state, flush| me.emit_buffered_plan(thread_id, state, &flush.key, None)),
                data: RefCell::new(ThreadData {
                    session: context.session.unwrap_or_else(|| ThreadSessionState::new(ThreadSessionStatus::Idle)),
                    historical_turns: HashMap::new(),
                    segments: IndexMap::new(),
                    turn_message_ids: IndexMap::new(),
                    turn_delivered_message_ids: HashMap::new(),
                    message_agent: HashMap::new(),
                    projected: HashSet::new(),
                    message_turn: IndexMap::new(),
                    reasoning_part_index: HashMap::new(),
                    assistant_phase_by_item_id: HashMap::new(),
                    message_kind: HashMap::new(),
                    plans: IndexMap::new(),
                    task_titles: HashMap::new(),
                    output_meta: HashMap::new(),
                    outbox: Vec::new(),
                    pending_updates: Vec::new(),
                }),
                coalesce_timer: RefCell::default(),
                chain: RefCell::new(Promise::resolved(())),
            }
        });
        self.threads.borrow_mut().insert(thread_id.to_owned(), state.clone());
        state
    }

    fn safe_context(&self, thread_id: &str) -> Option<IngestionThreadContext> {
        let lookup = self.options.thread_context.as_ref()?;
        lookup(thread_id).unwrap_or_else(|error| {
            self.warn("agent-chat/ingestion: threadContext failed", (&error).into());
            None
        })
    }

    // Emission

    fn envelope(&self, thread_id: &str, cause: Option<&RuntimeEvent>, occurred_at: &str) -> DomainEventBase {
        let refs = cause.and_then(|cause| cause.provider_refs.as_ref());
        let adapter_key = self.thread(thread_id).and_then(|state| Some(state.adapter.as_ref()?.to_string()));
        DomainEventBase {
            seq: 0,
            event_id: self.ids.event_id(),
            thread_id: thread_id.to_owned(),
            occurred_at: occurred_at.to_owned(),
            command_id: None,
            causation_event_id: cause.map(|cause| cause.event_id.clone()),
            metadata: DomainEventMetadata {
                provider_turn_id: refs.and_then(|refs| refs.provider_turn_id.clone()),
                provider_item_id: refs.and_then(|refs| refs.provider_item_id.clone()),
                adapter_key,
                request_id: cause.and_then(|cause| cause.request_id.clone()),
                ingested_at: Some(self.clock.now_iso()),
                origin: rt::Origin::new(),
            },
            origin: rt::Origin::new(),
        }
    }

    fn emit(&self, state: &ThreadState, thread_id: &str, cause: Option<&RuntimeEvent>, occurred_at: &str, body: impl Into<DomainEventBody>) {
        let event = DomainEvent::new(self.envelope(thread_id, cause, occurred_at), body);
        state.data().outbox.push(event);
    }

    fn emit_activity(&self, state: &ThreadState, thread_id: &str, cause: Option<&RuntimeEvent>, activity: ThreadActivityItem) {
        let occurred_at = activity.created_at.clone();
        self.emit(state, thread_id, cause, &occurred_at, ThreadActivityAppendedPayload { activity: Rc::new(activity), origin: rt::Origin::new() });
    }

    fn emit_message_delta(&self, thread_id: &str, state: &ThreadState, flush: &BufferFlush) {
        if !has_renderable_text(Some(&flush.text)) {
            return;
        }
        let role = message_stream_role_of(&flush.key);
        let (turn_id, agent_id) = {
            let mut data = state.data();
            let turn_id = data.message_turn.get(&flush.key).cloned().flatten();
            data.projected.insert(flush.key.clone());
            note_delivered(&mut data, turn_id.as_deref(), &flush.key);
            (turn_id, data.message_agent.get(&flush.key).cloned())
        };
        let occurred_at = if role == MessageStreamRole::Reasoning { flush.opened_at.clone() } else { self.clock.now_iso() };
        let (reasoning_kind, message_kind) = message_kind_fields(state, &flush.key, role);
        let payload = ThreadMessageSentPayload {
            streaming: true,
            turn_id,
            agent_id,
            reasoning_kind,
            message_kind,
            ..ThreadMessageSentPayload::new(&flush.key, message_role(role), &flush.text)
        };
        self.emit(state, thread_id, None, &occurred_at, payload);
    }

    fn emit_tool_output(&self, thread_id: &str, state: &ThreadState, flush: &BufferFlush) {
        let meta = state.data().output_meta.get(&flush.key).cloned();
        let Some(meta) = meta.filter(|_| !flush.text.is_empty()) else {
            return;
        };
        let payload = json!({ "toolUseId": meta.tool_use_id, "streamKind": meta.stream_kind.as_str(), "delta": flush.text });
        let id = self.ids.event_id();
        let activity = ThreadActivityItem {
            summary: "Tool output".to_owned(),
            turn_id: meta.turn_id,
            agent_id: meta.agent_id,
            updated_at: self.clock.now_iso(),
            ..ThreadActivityItem::new(id, ThreadActivityTone::Tool, "tool.output", payload, &flush.opened_at)
        };
        self.emit_activity(state, thread_id, None, activity);
    }

    /// Ship the outbox, running the §5.6 coalescer over it: `tool.updated` rows queue for 50 ms (512 max) so a burst of `item.updated`
    /// frames for one call becomes one row; any other event closes the window immediately, which is what preserves ordering.
    fn commit(&self, thread_id: &str, state: &Rc<ThreadState>, final_: bool) -> Promise<()> {
        let mut outbox = std::mem::take(&mut state.data().outbox);
        if outbox.is_empty() && !final_ {
            return state.chain();
        }
        // Streamed text is masked here, joined, not chunk by chunk at `ingest` (design 2026-10-14 §5 "Secrets"): a value split across deltas
        // or flushes.
        if let Some(secrets) = &self.options.secrets {
            outbox = secrets.mask_outgoing(thread_id, outbox, &|| self.ids.event_id(), final_);
        }
        let mut ship = Vec::new();
        for event in outbox {
            if is_tool_updated_event(&event) {
                let pending = {
                    let mut data = state.data();
                    data.pending_updates.push(event);
                    data.pending_updates.len()
                };
                if pending >= MAX_PENDING_UPDATES {
                    cancel_coalesce_window(state);
                    ship.extend(take_pending_updates(state));
                } else if state.coalesce_timer.borrow().is_none() {
                    self.open_coalesce_window(thread_id, state);
                }
                continue;
            }
            cancel_coalesce_window(state);
            ship.extend(take_pending_updates(state));
            ship.push(event);
        }
        if ship.is_empty() {
            return state.chain();
        }
        self.enqueue(thread_id, state, ship)
    }

    fn open_coalesce_window(&self, thread_id: &str, state: &Rc<ThreadState>) {
        let (me, weak, thread_id) = (self.me.clone(), Rc::downgrade(state), thread_id.to_owned());
        let timer = set_timeout(COALESCE_WINDOW_MS, move || {
            let (Some(me), Some(state)) = (me.upgrade(), weak.upgrade()) else {
                return;
            };
            state.coalesce_timer.take();
            let flushed = take_pending_updates(&state);
            if !flushed.is_empty() {
                me.enqueue(&thread_id, &state, flushed).detach();
            }
        });
        *state.coalesce_timer.borrow_mut() = Some(timer);
    }

    /// Queues one sink call behind the thread's others; the sink never runs on the caller's stack.
    fn enqueue(&self, thread_id: &str, state: &ThreadState, events: Vec<AppendableDomainEvent>) -> Promise<()> {
        let previous = state.chain();
        let (sink, logger, thread_id) = (self.options.sink.clone(), self.options.logger.clone(), thread_id.to_owned());
        let chain = rt::spawn(async move {
            // `then` never calls back on the caller's stack, a settled chain included.
            after_microtasks(1).await;
            previous.await;
            if let Err(error) = sink(&thread_id, events).await {
                // The sink is the store. A failed append must not take the host down; the thread's own error surfacing is the
                // orchestration's (§5.1 "a thread directory that fails to parse marks that thread error").
                if let Some(logger) = logger {
                    logger.warn("agent-chat/ingestion: sink failed", Some((&error).into()));
                }
            }
        });
        *state.chain.borrow_mut() = chain.clone();
        chain
    }

    /// Close an open coalescing window and ship its survivors immediately, ahead of anything the flush itself is about to emit. Every
    /// explicit flush seam (`flush_turn`, `finalize_reasoning`, `flush_thread`, `drain`) goes through this, otherwise a `tool.updated` that
    /// arrived less than 50 ms before a drain would sit in memory. It cannot go back through `commit`, which would simply re-open the window
    /// on the same rows.
    fn close_coalesce_window(&self, thread_id: &str, state: &ThreadState) {
        cancel_coalesce_window(state);
        let pending = take_pending_updates(state);
        if !pending.is_empty() {
            self.enqueue(thread_id, state, pending).detach();
        }
    }

    /// Close the open segment: deliver whatever is buffered, then write the completion. A completion with empty text keeps the accumulated
    /// body (§5.1), which is exactly what a finalise after a flush needs.
    fn finalize_segment(&self, thread_id: &str, state: &ThreadState, turn_id: &str, role: MessageStreamRole, input: Close<'_>, agent_id: Option<&str>) {
        self.finalize_segment_key(thread_id, state, &segment_key(turn_id, role, agent_id), turn_id, input);
    }

    fn finalize_segment_key(&self, thread_id: &str, state: &ThreadState, key: &str, turn_id: &str, input: Close<'_>) {
        let message_id = state.data().segments.get(key).and_then(|segment| segment.active_message_id.clone());
        let Some(message_id) = message_id else {
            return;
        };
        self.finalize_message(thread_id, state, &message_id, Some(turn_id), input);
        if let Some(segment) = state.data().segments.get_mut(key) {
            segment.active_message_id = None;
        }
    }

    fn finalize_message(&self, thread_id: &str, state: &ThreadState, message_id: &str, turn_id: Option<&str>, input: Close<'_>) {
        let buffered = state.messages.take(message_id);
        let opened_at = state.messages.opened_at(message_id, input.occurred_at);
        let role = message_stream_role_of(message_id);
        let agent_id = state.data().message_agent.get(message_id).cloned();
        let text = if buffered.is_empty() {
            input.fallback_text.filter(|text| has_renderable_text(Some(text))).unwrap_or("").to_owned()
        } else {
            buffered
        };
        let (reasoning_kind, message_kind) = message_kind_fields(state, message_id, role);
        let payload = |text: &str, streaming: bool| ThreadMessageSentPayload {
            streaming,
            turn_id: turn_id.map(str::to_owned),
            agent_id: agent_id.clone(),
            reasoning_kind,
            message_kind,
            ..ThreadMessageSentPayload::new(message_id, message_role(role), text)
        };
        if has_renderable_text(Some(&text)) {
            {
                let mut data = state.data();
                data.projected.insert(message_id.to_owned());
                note_delivered(&mut data, turn_id, message_id);
            }
            let occurred_at = if role == MessageStreamRole::Reasoning { opened_at.as_str() } else { input.occurred_at };
            self.emit(state, thread_id, input.cause, occurred_at, payload(&text, true));
        }
        let projected = state.data().projected.contains(message_id);
        if projected {
            self.emit(state, thread_id, input.cause, input.occurred_at, payload("", false));
        }
        forget_message(state, turn_id, message_id);
    }

    /// Deliver every buffered message of a turn WITHOUT closing its segments.
    fn flush_turn_buffers(&self, thread_id: &str, state: &ThreadState, turn_id: &str) {
        let message_ids = state.data().turn_message_ids.get(turn_id).cloned().unwrap_or_default();
        for message_id in message_ids {
            self.flush_message(thread_id, state, message_id);
        }
    }

    /// Deliver what one message has buffered, leaving it open.
    fn flush_message(&self, thread_id: &str, state: &ThreadState, message_id: String) {
        let text = state.messages.take(&message_id);
        if !has_renderable_text(Some(&text)) {
            return;
        }
        let opened_at = state.messages.opened_at(&message_id, &self.clock.now_iso());
        self.emit_message_delta(thread_id, state, &BufferFlush { key: message_id, text, opened_at });
    }

    /// Deliver what one item's output has buffered.
    fn flush_tool_output(&self, thread_id: &str, state: &ThreadState, key: String, fallback: &str) {
        let text = state.tool_output.take(&key);
        if !text.is_empty() {
            let opened_at = state.tool_output.opened_at(&key, fallback);
            self.emit_tool_output(thread_id, state, &BufferFlush { key, text, opened_at });
        }
    }

    /// Close every open message of a turn, then forget the turn's state.
    fn finalize_turn(&self, thread_id: &str, state: &ThreadState, turn_id: &str, input: Close<'_>) {
        // Every open segment of the turn, whoever owns it: a subagent's row must not be left streaming because the turn it rode ended.
        let segment_keys = turn_segment_keys(&state.data(), turn_id);
        for key in &segment_keys {
            self.finalize_segment_key(thread_id, state, key, turn_id, input);
        }
        let message_ids = state.data().turn_message_ids.get(turn_id).cloned().unwrap_or_default();
        for message_id in &message_ids {
            self.finalize_message(thread_id, state, message_id, Some(turn_id), input);
        }
        {
            let mut data = state.data();
            data.turn_message_ids.shift_remove(turn_id);
            for key in &segment_keys {
                data.segments.shift_remove(key);
            }
        }
        self.finalize_plans_for_turn(thread_id, state, turn_id, input.cause);
        // Nothing keyed on this turn can still be written to, so the dedupe and phase bookkeeping for it goes with it (Q1 #9).
        let left: Vec<String> = {
            let data = state.data();
            data.message_turn.iter().filter(|(_, turn)| turn.as_deref() == Some(turn_id)).map(|(message_id, _)| message_id.clone()).collect()
        };
        for message_id in left {
            forget_message(state, Some(turn_id), &message_id);
        }
        state.data().turn_delivered_message_ids.remove(turn_id);
    }

    // The proposal buffer (§5.1 `plan_text` / `turn.proposed.*`)

    /// Accumulate a proposal delta, and publish the row when the pacing says so.
    fn handle_plan_delta(&self, thread_id: &str, state: &ThreadState, event: &RuntimeEvent, delta: &str) {
        let plan_id = proposed_plan_id_from_event(event, thread_id);
        if append_plan(state, &plan_id, delta, &event.created_at, event.turn_id.as_deref(), event.agent_id.as_deref()) {
            self.emit_buffered_plan(thread_id, state, &plan_id, Some(event));
        }
    }

    /// Publish the accumulated proposal for `plan_id`, if there is any.
    fn emit_buffered_plan(&self, thread_id: &str, state: &ThreadState, plan_id: &str, cause: Option<&RuntimeEvent>) {
        let entry = state.data().plans.get(plan_id).cloned();
        if let Some(entry) = entry.filter(|entry| has_renderable_text(Some(&entry.text))) {
            self.emit_plan_row(thread_id, state, plan_id, entry, "turn.proposed.delta", cause);
        }
    }

    fn emit_plan_row(&self, thread_id: &str, state: &ThreadState, plan_id: &str, entry: PlanEntry, activity_kind: &str, cause: Option<&RuntimeEvent>) {
        let PlanEntry { text, created_at, turn_id, agent_id } = entry;
        // §5.1: a catch-all row carries that event's payload and its `turnId`/`agentId`. A proposal streamed inside a subagent keeps its
        // attribution, so it can be tied to a §7.6 roster row (R5 #8). The buffer remembers the agent, because the completion may arrive
        // without one.
        let agent_id = cause.and_then(|cause| cause.agent_id.clone()).or(agent_id);
        // One stable id per proposal, so a streaming card is replaced rather than appended to: the same "latest state" treatment
        // task.progress gets.
        let activity = ThreadActivityItem {
            summary: "Plan proposed".to_owned(),
            turn_id,
            agent_id,
            updated_at: self.clock.now_iso(),
            ..ThreadActivityItem::new(
                proposed_plan_activity_id(plan_id),
                ThreadActivityTone::Info,
                activity_kind,
                json!({ "planId": plan_id, "planMarkdown": text }),
                created_at,
            )
        };
        self.emit_activity(state, thread_id, cause, activity);
    }

    fn finalize_plan(
        &self,
        thread_id: &str,
        state: &ThreadState,
        plan_id: &str,
        turn_id: Option<&str>,
        cause: Option<&RuntimeEvent>,
        fallback_markdown: Option<&str>,
    ) {
        let entry = state.data().plans.shift_remove(plan_id);
        state.plan_pacer.discard(plan_id);
        let streamed = entry.as_ref().map(|entry| entry.text.as_str()).filter(|text| has_renderable_text(Some(text)));
        let Some(text) = streamed.or(fallback_markdown).filter(|text| has_renderable_text(Some(text))).map(str::to_owned) else {
            return;
        };
        // The completion often arrives without an agentId; the buffer is what remembers which subagent streamed the proposal (R5 #8).
        let (created_at, entry_turn_id, agent_id) = match entry {
            Some(entry) => (entry.created_at, entry.turn_id, entry.agent_id),
            None => (self.clock.now_iso(), None, None),
        };
        let row = PlanEntry { text, created_at, turn_id: turn_id.map(str::to_owned).or(entry_turn_id), agent_id };
        self.emit_plan_row(thread_id, state, plan_id, row, "turn.proposed.completed", cause);
    }

    fn finalize_plans_for_turn(&self, thread_id: &str, state: &ThreadState, turn_id: &str, cause: Option<&RuntimeEvent>) {
        let plan_id = format!("plan:{thread_id}:turn:{turn_id}");
        let open = state.data().plans.contains_key(&plan_id);
        if open {
            self.finalize_plan(thread_id, state, &plan_id, Some(turn_id), cause, None);
        }
    }

    // Translation

    fn translate(&self, thread_id: &str, state: &ThreadState, event: &RuntimeEvent) {
        let now = event.created_at.as_str();
        let event_turn_id = event.turn_id.as_deref();
        let close = Close::new(Some(event), now);

        // History is replayed through the same translator, but it is NOT live: it rebuilds the timeline and touches nothing else (E6).
        if is_historical_runtime_event(event) {
            self.translate_historical(thread_id, state, event, now, event_turn_id);
            return;
        }

        // --- buffered content ---
        if let RuntimeEventBody::ContentDelta(payload) = &event.body {
            self.handle_content_delta(thread_id, state, event, payload, now, event_turn_id);
        }

        // --- mandatory flush points (§5.6) ---
        // A `request.opened` and a BLOCKING `user-input.requested` flush and finalise the buffered assistant and reasoning text for that turn
        // BEFORE the request activity is appended, or the approval banner appears above text the agent had already produced.
        let pauses = match &event.body {
            RuntimeEventBody::RequestOpened(_) => true,
            RuntimeEventBody::UserInputRequested(payload) => payload.response_mode != Some(RuntimeUserInputResponseMode::Message),
            _ => false,
        };
        if let Some(pause_turn_id) = event_turn_id.filter(|_| pauses) {
            self.flush_turn_buffers(thread_id, state, pause_turn_id);
            // Scoped to whoever raised the request: an approval a subagent needs does not end the parent's paragraph, and vice versa.
            let owner = owner_of(event);
            self.finalize_segment(thread_id, state, pause_turn_id, MessageStreamRole::Reasoning, close, owner);
            self.finalize_segment(thread_id, state, pause_turn_id, MessageStreamRole::Assistant, close, owner);
        }

        if let (RuntimeEventBody::ItemStarted(payload), Some(turn_id)) = (&event.body, event_turn_id) {
            let owner = owner_of(event);
            // A TOOL `item.started` closes the active reasoning segment, or post-tool thinking is appended to a block that already sits above
            // the tool row. Gated on the same predicate the activity row is: a non-tool item never produces a row, so it must not break a
            // thinking block either.
            if payload.item_type.tool_lifecycle().is_some() {
                self.finalize_segment(thread_id, state, turn_id, MessageStreamRole::Reasoning, close, owner);
            }
            // An assistant `item.started` for ANOTHER item than the open assistant segment of its turn and owner means that segment's item was
            // abandoned: Codex drops an `agentMessage` mid-stream when the upstream stream is cut and silently re-samples (fixtures/codex 05,
            // t 17754–21063). Close it the way its own `item.completed` would, with the text it has, otherwise the new item streams into it
            // and inherits its kind. Every adapter completes an assistant item before it starts the next, so this fires only on an
            // abandonment: a restarted SAME item and another owner's item leave the segment alone.
            if payload.item_type == CanonicalItemType::AssistantMessage && event.item_id.is_some() {
                let open = open_segment(state, turn_id, MessageStreamRole::Assistant, owner);
                if open.is_some_and(|(base_key, _)| base_key != segment_base_key_from_event(event)) {
                    self.finalize_segment(thread_id, state, turn_id, MessageStreamRole::Assistant, close, owner);
                    state.data().segments.shift_remove(&segment_key(turn_id, MessageStreamRole::Assistant, owner));
                }
            }
        }

        // --- the provider's assistant-message phase (§7.3 `messageKind`) ---
        if let (Some(item), Some(item_id)) = (event.as_item_lifecycle(), event.item_id.as_deref())
            && item.payload.item_type == CanonicalItemType::AssistantMessage
            && let Some(phase) = assistant_phase(item.payload).phase
        {
            note_assistant_phase(state, item_id, phase, event_turn_id, owner_of(event));
        }

        if let RuntimeEventBody::ItemCompleted(payload) = &event.body {
            // --- an item's completion ends its tool-output buffer ---
            if let Some(item_id) = event.item_id.as_deref() {
                // Q1-9: `output_meta` is keyed by item, so a completed item's entry is dead. Drained first: `emit_tool_output` reads the meta,
                // so dropping it before the final spill would silently discard the last chunk of a command's output.
                let key = tool_output_buffer_key(thread_id, item_id);
                self.flush_tool_output(thread_id, state, key.clone(), now);
                state.data().output_meta.remove(&key);
            }

            // A LIVE `user_message` item is the provider echoing back the prompt the `/turn` command already appended (Codex does this), so it
            // is never a row: only the replayed one is (E6).

            // --- item completions that close a message ---
            match (payload.item_type, event_turn_id) {
                (CanonicalItemType::Reasoning, Some(turn_id)) => self.handle_reasoning_completion(thread_id, state, event, payload, now, turn_id),
                (CanonicalItemType::AssistantMessage, Some(turn_id)) => {
                    self.handle_assistant_completion(thread_id, state, event, payload, now, turn_id);
                }
                (CanonicalItemType::Reasoning | CanonicalItemType::AssistantMessage, None) => {
                    self.handle_turnless_completion(thread_id, state, event, payload, now);
                }
                _ => {}
            }
        }

        // --- proposals ---
        if let RuntimeEventBody::TurnProposedDelta(payload) = &event.body {
            self.handle_plan_delta(thread_id, state, event, &payload.delta);
        }
        if let RuntimeEventBody::TurnProposedCompleted(payload) = &event.body {
            let plan_id = proposed_plan_id_from_event(event, thread_id);
            self.finalize_plan(thread_id, state, &plan_id, event_turn_id, Some(event), Some(&payload.plan_markdown));
        }

        // --- turn end / session exit flush ---
        // Text lands BEFORE the status change that settles the turn, so a completion never arrives after the turn has been folded shut.
        if let (RuntimeEventBody::TurnCompleted(_) | RuntimeEventBody::TurnAborted(_), Some(turn_id)) = (&event.body, event_turn_id) {
            self.finalize_turn(thread_id, state, turn_id, close);
        }
        let session_exited = matches!(event.body, RuntimeEventBody::SessionExited(_));
        if session_exited {
            self.flush_thread_state(thread_id, state, close);
        }

        // --- session lifecycle ---
        if is_session_lifecycle_event(event) {
            self.handle_session_lifecycle(thread_id, state, event, now, event_turn_id);
        }

        // --- title ---
        if let RuntimeEventBody::ThreadMetadataUpdated(payload) = &event.body {
            let name = payload.name.as_deref().map(str16::trim).filter(|name| !name.is_empty());
            if let Some(name) = name.filter(|_| !self.safe_context(thread_id).is_some_and(|context| context.title_manual)) {
                let payload = ThreadMetaUpdatedPayload { title: Some(name.to_owned()), ..Default::default() };
                self.emit(state, thread_id, Some(event), now, payload);
            }
        }

        // --- placeholder checkpoint (§5.4) ---
        if let (RuntimeEventBody::TurnDiffUpdated(_), Some(turn_id)) = (&event.body, event_turn_id) {
            self.handle_provider_diff(thread_id, state, event, now, turn_id);
        }

        // --- background liveness (§3.1) ---
        let described = match &event.body {
            RuntimeEventBody::TaskStarted(payload) => Some((&payload.task_id, payload.description.as_deref())),
            RuntimeEventBody::TaskProgress(payload) => Some((&payload.task_id, Some(payload.description.as_str()))),
            RuntimeEventBody::TaskUpdated(payload) => Some((&payload.task_id, None)),
            RuntimeEventBody::TaskCompleted(payload) => Some((&payload.task_id, None)),
            _ => None,
        };
        if let Some((task_id, description)) = described {
            self.options.liveness.observe(event);
            if let Some(description) = description.map(str16::trim).filter(|description| !description.is_empty()) {
                state.data().task_titles.insert(task_id.clone(), description.to_owned());
            }
        }
        if session_exited {
            self.options.liveness.clear(thread_id);
        }

        // --- account events are provider-snapshot facts, not thread facts ---
        if matches!(event.body, RuntimeEventBody::AuthStatus(_) | RuntimeEventBody::AccountRateLimitsUpdated(_))
            && let Some(on_account_event) = &self.options.on_account_event
            && let Err(error) = on_account_event(event)
        {
            self.warn("agent-chat/ingestion: onAccountEvent failed", (&error).into());
        }

        // --- activities ---
        // Q1-9: the remembered description exists to title exactly this event, so its life ends here.
        let task_title = match &event.body {
            RuntimeEventBody::TaskCompleted(payload) => state.data().task_titles.remove(&payload.task_id),
            _ => None,
        };
        self.emit_event_activities(thread_id, state, event, task_title.as_deref());

        // Segment state and buffered text die with the session (§5.1).
        if session_exited {
            clear_thread_state(state);
        }
    }

    fn handle_session_lifecycle(&self, thread_id: &str, state: &ThreadState, event: &RuntimeEvent, now: &str, event_turn_id: Option<&str>) {
        // Ingestion's own memory is authoritative once it has seen the thread: the head is written *from* these events, so re-reading it per
        // event would race a not-yet-applied `turn.started` and map the next `session.started` to `ready` instead of `running`. The head is
        // the SEED only: `state_for` takes it when the thread is first touched, which is exactly the §3.3 post-restart case.
        let previous = state.data().session.clone();
        let next = next_session_state(NextSessionStateInput { event, previous: &previous });
        // The provider's per-turn numbers ride the event that settles the turn (E10): `turn.completed` is the only frame that carries them,
        // and the fold settles from session status, so anywhere else they would arrive after the turn had already closed.
        let (token_usage, total_cost_usd) = match &event.body {
            RuntimeEventBody::TurnCompleted(payload) => (payload.token_usage.clone(), payload.total_cost_usd),
            RuntimeEventBody::TurnAborted(payload) => (payload.token_usage.clone(), None),
            _ => (None, None),
        };
        let turn = event_turn_id
            .filter(|_| token_usage.is_some() || total_cost_usd.is_some())
            .map(|turn_id| ThreadSessionSetTurn { turn_id: turn_id.to_owned(), token_usage, total_cost_usd, origin: rt::Origin::new() });
        state.data().session = next.clone();
        if same_session_state(&previous, &next, event) && turn.is_none() {
            return;
        }
        // A rewind can switch the provider conversation between lifecycle events. Let the fold keep that cursor until the provider supplies a
        // new one, even if ingestion still remembers the pre-rewind one.
        let resumed = event.as_session_started().is_some_and(|started| started.payload.resume.is_some());
        let session = if resumed { next } else { ThreadSessionState { resume_cursor: None, ..next } };
        self.emit(state, thread_id, Some(event), now, ThreadSessionSetPayload { session, turn, origin: rt::Origin::new() });
    }

    /// Rebuild the timeline of a thread whose provider replays nothing onto its message stream (§4.5): every event here describes something
    /// that already happened.
    ///
    /// What it deliberately does NOT do, because a replayed row must never look live: no `thread.session-set` (the live session is
    /// untouched), no liveness, no placeholder checkpoint, no retitle, no buffering: history is complete text and arrives as finished
    /// `item.completed` rows.
    fn translate_historical(&self, thread_id: &str, state: &ThreadState, event: &RuntimeEvent, now: &str, event_turn_id: Option<&str>) {
        let payload = match (&event.body, event_turn_id) {
            (RuntimeEventBody::TurnStarted(_), Some(turn_id)) => {
                // Remembered, not written: the row is minted once, already settled, at `turn.completed`, so a half-replayed transcript leaves
                // no running turn.
                let mut data = state.data();
                data.historical_turns
                    .entry(turn_id.to_owned())
                    .or_insert_with(|| HistoricalTurn { started_at: now.to_owned(), ..Default::default() });
                return;
            }
            (RuntimeEventBody::TurnCompleted(payload), turn_id) => {
                let turn_state = match payload.state {
                    RuntimeTurnState::Completed => TurnState::Completed,
                    RuntimeTurnState::Failed => TurnState::Failed,
                    RuntimeTurnState::Interrupted | RuntimeTurnState::Cancelled => TurnState::Interrupted,
                };
                self.settle_historical_turn(thread_id, state, event, turn_id, turn_state, payload.token_usage.clone());
                return;
            }
            (RuntimeEventBody::TurnAborted(payload), turn_id) => {
                self.settle_historical_turn(thread_id, state, event, turn_id, TurnState::Interrupted, payload.token_usage.clone());
                return;
            }
            (RuntimeEventBody::ItemCompleted(payload), _) => payload,
            _ => {
                // Everything else a projection emits (tool rows, plans, warnings) goes down the ordinary activity path.
                self.emit_event_activities(thread_id, state, event, None);
                return;
            }
        };

        let text = historical_item_text(payload.detail.as_deref(), payload.data.as_ref());
        match payload.item_type {
            CanonicalItemType::UserMessage => {
                let Some(text) = text else {
                    return;
                };
                let message_id = historical_user_message_id(event);
                {
                    let mut data = state.data();
                    if let Some(turn) = event_turn_id.and_then(|turn_id| data.historical_turns.get_mut(turn_id)) {
                        // One bubble per thing the user said: a provider that echoes the prompt as more than one item must not produce a stack
                        // of identical bubbles. A DIFFERENT text in the same turn is the user's too (a steer, an answer sent while the turn
                        // ran; Codex keeps those in the turn) and was a bubble live. The turn still opens at its first.
                        if !turn.user_texts.insert(text.to_owned()) {
                            return;
                        }
                        turn.user_message_id.get_or_insert_with(|| message_id.clone());
                    }
                }
                // Complete by construction; history never streams. No attachments and no context: the bytes are long gone and the composer
                // chips were never part of the provider's transcript.
                let payload = ThreadMessageSentPayload {
                    turn_id: event.turn_id.clone(),
                    ..ThreadMessageSentPayload::new(message_id, ThreadMessageRole::User, text)
                };
                self.emit(state, thread_id, Some(event), now, payload);
            }
            CanonicalItemType::AssistantMessage | CanonicalItemType::Reasoning => {
                let Some(text) = text else {
                    return;
                };
                let base_key = event.item_id.as_ref().unwrap_or(&event.event_id);
                let (role, message_id, message_kind) = if payload.item_type == CanonicalItemType::Reasoning {
                    (ThreadMessageRole::Reasoning, segment_message_id(&format!("snapshot:{base_key}"), 0, MessageStreamRole::Reasoning), None)
                } else {
                    let message_id = segment_message_id(base_key, 0, MessageStreamRole::Assistant);
                    let mut data = state.data();
                    if let Some(turn) = event_turn_id.and_then(|turn_id| data.historical_turns.get_mut(turn_id)) {
                        turn.assistant_message_id.get_or_insert_with(|| message_id.clone());
                    }
                    // Only the phase is asked here: a replayed row's `detail` is its text even when that text spells the phase, and the live
                    // stream keeps the same message, so reading it as a marker would lose it on resume alone.
                    let kind = assistant_phase(payload).phase.unwrap_or(ThreadMessageKind::Answer);
                    (ThreadMessageRole::Assistant, message_id, Some(kind))
                };
                let payload = ThreadMessageSentPayload {
                    turn_id: event.turn_id.clone(),
                    message_kind,
                    ..ThreadMessageSentPayload::new(message_id, role, text)
                };
                self.emit(state, thread_id, Some(event), now, payload);
            }
            // A tool-shaped item replays as the activity row it always was.
            _ => self.emit_event_activities(thread_id, state, event, None),
        }
    }

    fn settle_historical_turn(
        &self,
        thread_id: &str,
        state: &ThreadState,
        event: &RuntimeEvent,
        turn_id: Option<&str>,
        turn_state: TurnState,
        token_usage: Option<TurnTokenUsage>,
    ) {
        let Some(turn_id) = turn_id else {
            return;
        };
        let turn = state.data().historical_turns.remove(turn_id);
        // The row's `requestedAt`/`startedAt` come from the envelope, so a replayed turn keeps the duration the provider recorded.
        let (started_at, user_message_id, assistant_message_id) = match turn {
            Some(turn) => (turn.started_at, turn.user_message_id, turn.assistant_message_id),
            None => (event.created_at.clone(), None, None),
        };
        let settled = ThreadTurnStartSettled { state: turn_state, token_usage, completed_at: event.created_at.clone(), assistant_message_id, origin: rt::Origin::new() };
        let payload = ThreadTurnStartRequestedPayload {
            settled: Some(settled),
            ..ThreadTurnStartRequestedPayload::new(Some(turn_id.to_owned()), user_message_id.unwrap_or_default(), DEFAULT_INTERACTION_MODE)
        };
        self.emit(state, thread_id, Some(event), &started_at, payload);
    }

    /// The activity rows of one event, live or replayed.
    ///
    /// §5.6: a `tool.updated` row is persisted **already slimmed**. Every other row keeps its full payload on disk and is slimmed on the way
    /// to the wire.
    fn emit_event_activities(&self, thread_id: &str, state: &ThreadState, event: &RuntimeEvent, task_title: Option<&str>) {
        let options = RuntimeEventToActivitiesOptions { task_title, session_tool_names: self.options.session_tool_names.as_deref() };
        for mut activity in runtime_event_to_activities(event, options) {
            if activity.activity_kind == "tool.updated"
                && let Cow::Owned(slimmed) = slim_activity_payload(&activity.payload)
            {
                activity.payload = slimmed;
            }
            self.emit_activity(state, thread_id, Some(event), activity);
        }
    }

    fn handle_content_delta(
        &self,
        thread_id: &str,
        state: &ThreadState,
        event: &RuntimeEvent,
        payload: &ContentDeltaPayload,
        now: &str,
        event_turn_id: Option<&str>,
    ) {
        let (stream_kind, delta) = (payload.stream_kind, payload.delta.as_str());
        if delta.is_empty() {
            return;
        }
        let close = Close::new(Some(event), now);
        // Which agent's paragraph this is. A subagent streams into the parent's turn, so the owner, not the turn, is what keeps the two apart.
        let owner = owner_of(event);
        match stream_kind {
            RuntimeContentStreamKind::ReasoningText | RuntimeContentStreamKind::ReasoningSummaryText => {
                let base_key = reasoning_segment_base_key_from_event(event, stream_kind);
                // Every SEGMENTED close path for a thinking block is keyed by turn, but grok really does emit reasoning before `turn.started`,
                // so a turnless delta is buffered under its own event-derived id, exactly as turnless assistant text is. It closes from
                // `flush_thread_state`, which walks `message_turn` rather than the segment map (R5 #7).
                let message_id = match event_turn_id {
                    None => segment_message_id(&base_key, 0, MessageStreamRole::Reasoning),
                    Some(turn_id) => match open_segment(state, turn_id, MessageStreamRole::Reasoning, owner) {
                        Some((open_base_key, active)) if open_base_key == base_key => active,
                        open => {
                            if open.is_some() {
                                self.finalize_segment(thread_id, state, turn_id, MessageStreamRole::Reasoning, close, owner);
                            }
                            start_segment(state, turn_id, &base_key, MessageStreamRole::Reasoning, owner)
                        }
                    },
                };
                remember_message(state, event_turn_id, &message_id, owner);

                // Codex splits a reasoning trace into indexed parts, summary and raw alike. The index is the only signal that one part ended
                // and the next began, so the blank line that keeps them readable is inserted here.
                let mut text = Cow::Borrowed(delta);
                if let Some(part_index) = payload.summary_index.or(payload.content_index) {
                    let last = state.data().reasoning_part_index.insert(message_id.clone(), part_index);
                    if last.is_some_and(|last| last >= 0 && last != part_index) {
                        text = Cow::Owned(format!("\n\n{delta}"));
                    }
                }
                self.append_message(thread_id, state, message_id, &text, now);
            }
            RuntimeContentStreamKind::AssistantText => {
                // Visible text ends the thinking block that preceded it, so the next block does not swallow this answer: the SAME author's
                // thinking block, since a subagent speaking says nothing about the parent's.
                if let Some(turn_id) = event_turn_id {
                    self.finalize_segment(thread_id, state, turn_id, MessageStreamRole::Reasoning, close, owner);
                }
                let base_key = segment_base_key_from_event(event);
                let message_id = match event_turn_id {
                    None => segment_message_id(&base_key, 0, MessageStreamRole::Assistant),
                    Some(turn_id) => active_segment_id(state, turn_id, MessageStreamRole::Assistant, owner)
                        .unwrap_or_else(|| start_segment(state, turn_id, &base_key, MessageStreamRole::Assistant, owner)),
                };
                remember_message(state, event_turn_id, &message_id, owner);
                // The phase may have arrived on the item BEFORE the first delta.
                if let Some(item_id) = &event.item_id {
                    let mut data = state.data();
                    if !data.message_kind.contains_key(&message_id)
                        && let Some(phase) = data.assistant_phase_by_item_id.get(item_id).copied()
                    {
                        data.message_kind.insert(message_id.clone(), phase);
                    }
                }
                self.append_message(thread_id, state, message_id, delta, now);
            }
            RuntimeContentStreamKind::PlanText => self.handle_plan_delta(thread_id, state, event, delta),
            RuntimeContentStreamKind::CommandOutput | RuntimeContentStreamKind::FileChangeOutput => {
                let Some(item_id) = &event.item_id else {
                    return;
                };
                // §5.6: keyed by ITEM ID, so one item that emits both a command-output and a file-change-output stream shares one 250 ms / 8 KB
                // buffer and one row rather than two interleaved ones (R5 #9).
                let key = tool_output_buffer_key(thread_id, item_id);
                let meta = OutputMeta {
                    tool_use_id: item_id.clone(),
                    stream_kind,
                    turn_id: event.turn_id.clone(),
                    agent_id: event.agent_id.clone(),
                };
                state.data().output_meta.insert(key.clone(), meta);
                let text = state.tool_output.append(&key, delta, now);
                if !text.is_empty() {
                    let opened_at = state.tool_output.opened_at(&key, now);
                    self.emit_tool_output(thread_id, state, &BufferFlush { key, text, opened_at });
                }
            }
            // `unknown` carries no renderable stream. Dropped, as in T3.
            RuntimeContentStreamKind::Unknown => {}
        }
    }

    /// Buffer a message's delta, and deliver what the buffer lets go.
    fn append_message(&self, thread_id: &str, state: &ThreadState, message_id: String, delta: &str, now: &str) {
        let text = state.messages.append(&message_id, delta, now);
        if !text.is_empty() {
            let opened_at = state.messages.opened_at(&message_id, now);
            self.emit_message_delta(thread_id, state, &BufferFlush { key: message_id, text, opened_at });
        }
    }

    fn handle_reasoning_completion(
        &self,
        thread_id: &str,
        state: &ThreadState,
        event: &RuntimeEvent,
        payload: &ItemLifecyclePayload,
        now: &str,
        turn_id: &str,
    ) {
        let owner = owner_of(event);
        let detail = payload.detail.as_deref().filter(|detail| has_renderable_text(Some(detail)));
        if let Some(active) = active_segment_id(state, turn_id, MessageStreamRole::Reasoning, owner) {
            // The item detail is a whole-block snapshot, so it may only stand in for deltas that never arrived. Appending it to a streamed
            // block would print the reasoning twice.
            let streamed = state.data().projected.contains(&active) || state.messages.has(&active);
            let close = Close { fallback_text: detail.filter(|_| !streamed), ..Close::new(Some(event), now) };
            self.finalize_segment(thread_id, state, turn_id, MessageStreamRole::Reasoning, close, owner);
            return;
        }
        // Segment state outlives a closed block, so its presence means this turn already streamed a trace (this author's) and the snapshot
        // would duplicate it.
        let already_streamed = state.data().segments.contains_key(&segment_key(turn_id, MessageStreamRole::Reasoning, owner));
        let Some(detail) = detail.filter(|_| !already_streamed) else {
            return;
        };
        // A provider can report a whole block at once without streaming it. The id is derived from the item so a repeated completion rewrites
        // that row instead of adding a copy.
        let snapshot_key = format!("snapshot:{}", event.item_id.as_ref().unwrap_or(&event.event_id));
        let snapshot_id = segment_message_id(&owned_base_key(&snapshot_key, owner), 0, MessageStreamRole::Reasoning);
        // A whole-block snapshot arrived with no stream kind, so `reasoning_kind` stays absent and the row renders without a badge rather than
        // guessing.
        for (text, streaming) in [(detail, true), ("", false)] {
            let payload = ThreadMessageSentPayload {
                streaming,
                turn_id: Some(turn_id.to_owned()),
                agent_id: owner.map(str::to_owned),
                ..ThreadMessageSentPayload::new(&snapshot_id, ThreadMessageRole::Reasoning, text)
            };
            self.emit(state, thread_id, Some(event), now, payload);
        }
    }

    fn handle_assistant_completion(
        &self,
        thread_id: &str,
        state: &ThreadState,
        event: &RuntimeEvent,
        payload: &ItemLifecyclePayload,
        now: &str,
        turn_id: &str,
    ) {
        let owner = owner_of(event);
        self.finalize_segment(thread_id, state, turn_id, MessageStreamRole::Reasoning, Close::new(Some(event), now), owner);
        let active = active_segment_id(state, turn_id, MessageStreamRole::Assistant, owner);
        let is_active = active.is_some();
        let message_id = active.unwrap_or_else(|| segment_message_id(&segment_base_key_from_event(event), 0, MessageStreamRole::Assistant));
        let text = assistant_completion_text(payload);
        // `projected` forgets a message the moment a prompt finalises it, so the turn's own delivered record is asked too: a completion
        // arriving after a prompt closed its message must write nothing (the prompt already sent the close) rather than append its text a
        // second time.
        let streamed = state.messages.has(&message_id) || {
            let data = state.data();
            data.projected.contains(&message_id)
                || data.turn_delivered_message_ids.get(turn_id).is_some_and(|delivered| delivered.contains(&message_id))
        };
        if !is_active && !streamed && text.is_none() {
            // Nothing to complete: no stream ever opened and the completion is empty.
            return;
        }
        remember_message(state, Some(turn_id), &message_id, owner);
        // The completion's text is a whole-message snapshot: it may only stand in for deltas that never arrived, or the text prints twice.
        let close = Close { fallback_text: text.filter(|_| !streamed), ..Close::new(Some(event), now) };
        if is_active {
            self.finalize_segment(thread_id, state, turn_id, MessageStreamRole::Assistant, close, owner);
        } else {
            self.finalize_message(thread_id, state, &message_id, Some(turn_id), close);
        }
        state.data().segments.shift_remove(&segment_key(turn_id, MessageStreamRole::Assistant, owner));
    }

    /// A TURNLESS completion closes the turnless message its own deltas opened: the id `handle_content_delta` minted for it with no turn (for
    /// reasoning, its `summary:` or `raw:` stream). With no turn there is no segment and no turn end to close it, and a background subagent
    /// reports exactly there: Claude CLI 2.1.280 runs agents in the background by default, and their words read "Thinking" until a session
    /// stop, or for good once a host restart forgot the buffer. The completion's text stands in only if nothing streamed, as in a turn; a
    /// completion that opened no message still writes nothing.
    fn handle_turnless_completion(&self, thread_id: &str, state: &ThreadState, event: &RuntimeEvent, payload: &ItemLifecyclePayload, now: &str) {
        let (message_ids, text) = if payload.item_type == CanonicalItemType::Reasoning {
            let id = |stream_kind| segment_message_id(&reasoning_segment_base_key_from_event(event, stream_kind), 0, MessageStreamRole::Reasoning);
            let ids = vec![id(RuntimeContentStreamKind::ReasoningSummaryText), id(RuntimeContentStreamKind::ReasoningText)];
            (ids, payload.detail.as_deref())
        } else {
            let id = segment_message_id(&segment_base_key_from_event(event), 0, MessageStreamRole::Assistant);
            (vec![id], assistant_completion_text(payload))
        };
        for message_id in message_ids {
            // Turnless only: the same id inside a turn is that turn's segment, and the turn's own close paths own it.
            let turnless = matches!(state.data().message_turn.get(&message_id), Some(None));
            if !turnless {
                continue;
            }
            let streamed = state.data().projected.contains(&message_id) || state.messages.has(&message_id);
            let close = Close { fallback_text: text.filter(|_| !streamed), ..Close::new(Some(event), now) };
            self.finalize_message(thread_id, state, &message_id, None, close);
        }
    }

    fn handle_provider_diff(&self, thread_id: &str, state: &ThreadState, event: &RuntimeEvent, now: &str, turn_id: &str) {
        let Some(placeholder_checkpoint) = &self.options.placeholder_checkpoint else {
            return;
        };
        let resolved = placeholder_checkpoint(PlaceholderCheckpointInput {
            thread_id: thread_id.to_owned(),
            turn_id: turn_id.to_owned(),
            event_id: event.event_id.clone(),
            created_at: now.to_owned(),
        });
        let turn_count = match resolved {
            Ok(Some(PlaceholderCheckpoint { turn_count })) => turn_count,
            Ok(None) => return,
            Err(error) => {
                self.warn("agent-chat/ingestion: placeholderCheckpoint failed", (&error).into());
                return;
            }
        };
        let payload = ThreadTurnDiffCompletedPayload {
            turn_count,
            turn_id: Some(turn_id.to_owned()),
            r#ref: format!("provider-diff:{}", event.event_id),
            status: CheckpointStatus::Missing,
            files: Vec::new(),
            // The turn's REAL anchor, or null, never a synthesised one. The `itemId` on a `turn.diff.updated` frame names the diff item, not an
            // assistant message, and the fold's `payload.assistantMessageId ?? turn.assistantMessageId` would make that phantom permanent.
            // Null lets the fold keep what it stamped from the real assistant message (R5 #3).
            assistant_message_id: active_segment_id(state, turn_id, MessageStreamRole::Assistant, None),
            completed_at: now.to_owned(),
            origin: rt::Origin::new(),
        };
        self.emit(state, thread_id, Some(event), now, payload);
    }

    fn flush_thread_state(&self, thread_id: &str, state: &ThreadState, input: Close<'_>) {
        let turn_ids: Vec<String> = state.data().turn_message_ids.keys().cloned().collect();
        for turn_id in turn_ids {
            self.finalize_turn(thread_id, state, &turn_id, input);
        }
        let messages: Vec<(String, Option<String>)> =
            state.data().message_turn.iter().map(|(message_id, turn_id)| (message_id.clone(), turn_id.clone())).collect();
        for (message_id, turn_id) in messages {
            self.finalize_message(thread_id, state, &message_id, turn_id.as_deref(), input);
        }
        for key in state.tool_output.keys() {
            self.flush_tool_output(thread_id, state, key, input.occurred_at);
        }
        let plan_ids: Vec<String> = state.data().plans.keys().cloned().collect();
        for plan_id in plan_ids {
            self.finalize_plan(thread_id, state, &plan_id, None, input.cause, None);
        }
    }

    /// Deliver everything a thread has buffered without closing any message: a drain is a synchronisation point, not a turn end.
    fn drain_thread(&self, thread_id: &str, state: &Rc<ThreadState>, final_: bool) -> Promise<()> {
        let message_ids: Vec<String> = state.data().message_turn.keys().cloned().collect();
        for message_id in message_ids {
            self.flush_message(thread_id, state, message_id);
        }
        for key in state.tool_output.keys() {
            self.flush_tool_output(thread_id, state, key, &self.clock.now_iso());
        }
        for plan_id in state.plan_pacer.keys() {
            state.plan_pacer.take(&plan_id);
            self.emit_buffered_plan(thread_id, state, &plan_id, None);
        }
        self.close_coalesce_window(thread_id, state);
        self.commit(thread_id, state, final_)
    }
}

/// The promise of an async call whose last step is `chain`.
fn finished(chain: Promise<()>) -> Promise<Result<()>> {
    rt::spawn(async move {
        chain.await;
        Ok(())
    })
}

impl Ingestion for HostIngestion {
    /// TS also turns a throw of the translation into a `runtime.warning` row (§10). Nothing here can fail: a frame of the wrong shape has no
    /// [`RuntimeEvent`], and every hook's failure is caught where it is called.
    fn ingest(&self, event: Rc<RuntimeEvent>) -> Promise<Result<()>> {
        // First, before a warning could quote it: a secret never goes further.
        let event = match &self.options.secrets {
            Some(secrets) => secrets.redact_event(event),
            None => event,
        };
        if event.thread_id.is_empty() {
            self.warn("agent-chat/ingestion: unusable runtime event", rt::json::to_value(&*event).into());
            return Promise::resolved(Ok(()));
        }
        let state = self.state_for(&event.thread_id);
        self.translate(&event.thread_id, &state, &event);
        finished(self.commit(&event.thread_id, &state, false))
    }
    fn flush_turn(&self, thread_id: &str, turn_id: Option<&str>) -> Promise<Result<()>> {
        let Some(state) = self.thread(thread_id) else {
            return Promise::resolved(Ok(()));
        };
        let occurred_at = self.clock.now_iso();
        let close = Close::new(None, &occurred_at);
        match turn_id {
            None => self.flush_thread_state(thread_id, &state, close),
            Some(turn_id) => self.finalize_turn(thread_id, &state, turn_id, close),
        }
        self.close_coalesce_window(thread_id, &state);
        finished(self.commit(thread_id, &state, false))
    }
    fn finalize_reasoning(&self, thread_id: &str, turn_id: Option<&str>) -> Promise<Result<()>> {
        let Some(state) = self.thread(thread_id) else {
            return Promise::resolved(Ok(()));
        };
        let occurred_at = self.clock.now_iso();
        let turn_ids = match turn_id {
            None => state.data().turn_message_ids.keys().cloned().collect(),
            Some(turn_id) => vec![turn_id.to_owned()],
        };
        for turn_id in turn_ids {
            self.finalize_segment(thread_id, &state, &turn_id, MessageStreamRole::Reasoning, Close::new(None, &occurred_at), None);
        }
        self.close_coalesce_window(thread_id, &state);
        finished(self.commit(thread_id, &state, false))
    }
    fn flush_thread(&self, thread_id: &str) -> Promise<Result<()>> {
        let Some(state) = self.thread(thread_id) else {
            return Promise::resolved(Ok(()));
        };
        self.flush_thread_state(thread_id, &state, Close::new(None, &self.clock.now_iso()));
        self.close_coalesce_window(thread_id, &state);
        finished(self.commit(thread_id, &state, true))
    }
    fn forget(&self, thread_id: &str) -> Promise<Result<()>> {
        if let Some(secrets) = &self.options.secrets {
            secrets.forget(thread_id);
        }
        // Drop the entry first, so a buffer timer that fires during the awaited chain cannot resurrect it through `state_for`.
        let Some(state) = self.threads.borrow_mut().shift_remove(thread_id) else {
            return Promise::resolved(Ok(()));
        };
        cancel_coalesce_window(&state);
        {
            let mut data = state.data();
            data.pending_updates.clear();
            data.outbox.clear();
        }
        clear_thread_state(&state);
        self.options.liveness.clear(thread_id);
        // Let an append already in flight settle, so the caller can delete the thread directory knowing nothing else will write to it.
        finished(state.chain())
    }
    fn drain(&self, options: IngestionDrainOptions) -> Promise<Result<()>> {
        let Some(me) = self.me.upgrade() else {
            return Promise::resolved(Ok(()));
        };
        rt::spawn(async move {
            let threads: Vec<(String, Rc<ThreadState>)> = me.threads.borrow().iter().map(|(id, state)| (id.clone(), state.clone())).collect();
            for (thread_id, state) in threads {
                me.drain_thread(&thread_id, &state, options.final_).await;
            }
            // Awaiting each chain again is cheap and covers a commit that landed while an earlier chain was awaited.
            let chains: Vec<Promise<()>> = me.threads.borrow().values().map(|state| state.chain()).collect();
            for chain in chains {
                chain.await;
            }
            Ok(())
        })
    }
}

/// The host's ingestion. Keep the `Rc`: a pending buffer or coalescing timer of a dropped one delivers nothing.
pub fn create_ingestion(options: IngestionOptions) -> Rc<dyn Ingestion> {
    let clock = options.clock.clone().unwrap_or_else(system_clock);
    let ids = options.id_gen.clone().unwrap_or_else(default_id_gen);
    Rc::new_cyclic(|me| HostIngestion { me: me.clone(), options, clock, ids, threads: RefCell::default() })
}

#[cfg(test)]
#[path = "activities_test.rs"]
mod activities_test;
#[cfg(test)]
#[path = "history_test.rs"]
mod history_test;
#[cfg(test)]
#[path = "index_test.rs"]
mod index_test;
#[cfg(test)]
#[path = "session_status_test.rs"]
mod session_status_test;
