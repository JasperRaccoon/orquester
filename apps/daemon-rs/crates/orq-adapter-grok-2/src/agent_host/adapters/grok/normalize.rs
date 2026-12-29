//! Port of apps/daemon/src/agent-host/adapters/grok/normalize.ts
//!
//! Grok adapter: provider frames → the runtime event union.
//!
//! Ported from T3 Code (MIT): `apps/server/src/provider/acp/AcpRuntimeModel.ts` (the `session/update` switch),
//! `apps/server/src/provider/acp/AcpCoreRuntimeEvents.ts` (normalised → runtime events) and
//! `apps/server/src/provider/Layers/GrokAdapter.ts` (the notification pump).
//!
//! This module is **deliberately transport-free**: it takes decoded frames and returns events, so a replay test can feed it a recorded
//! `.ndjson` and assert the emitted sequence without a child process. Everything stateful it needs lives on the instance.
//!
//! [`GrokNormalizer`] is the class the session and the tests drive, and the frame routing: the ACP `session/update` switch and the
//! private channel's, a subagent's child session's frames included. What a frame does to the work the normaliser tracks is in the module
//! for its concern: `segments.rs`, `tool_calls.rs`, `subagents.rs`, `background_tasks.rs`, `loops.rs`. The session's goal is the
//! thread's goal: `GrokGoalTracker` (`goal.rs`), which this one holds, as it holds the replayed history.
//!
//! The rule: every unrecognised `sessionUpdate`, ACP's or the vendor's, emits `runtime.warning`, which never ends an active turn.
use super::background_tasks::{
    self, BackgroundTaskRun, BackgroundTaskType, PARENT_SCOPE, TaskEndSource, TaskScope, end_shell, fold_background_tasks, monitor_event,
    shell_linkage, task_backgrounded, task_completed,
};
use super::history::GrokHistoryCollector;
use super::loops::{loop_completed, scheduled_task};
use super::normalizer_state::{self, GrokNormalizerState, create_normalizer_state, raw_frame, text_argument};
use super::segments::{SegmentsOfTurn, child_reasoning, child_text, close_assistant_segment, close_child_segments, content_delta};
use super::subagents::{
    ChildSession, HeldSpawnCall, child_prompt_chunk, close_subagent, cut_unspawned_launch, held_spawn_named, join_held_spawn,
    join_held_spawns, subagent_finished, subagent_progress, subagent_spawned,
};
use super::tool_calls::{ToolCallFrame, ToolTrack, fail_tool, tool_call};
use indexmap::IndexMap;
use orq_adapter_grok_1::agent_host::adapters::grok::acp::generated::schema::{ContentBlock, PlanEntryStatus, SessionUpdate};
use orq_adapter_grok_1::agent_host::adapters::grok::acp::generated::xai::{XaiAskUserQuestionParams, XaiBackgroundTask, XaiUsage};
use orq_adapter_grok_1::agent_host::adapters::grok::goal::{GrokGoalTracker, GrokGoalTrackerOptions, GrokSessionOpened};
use orq_adapter_grok_1::agent_host::adapters::grok::usage::{parse_response_completed_usage, parse_xai_usage, turn_token_usage};
use orq_adapter_grok_1::agent_host::adapters::grok::xai_meta::{context_tokens_of, is_replay_frame};
use orq_agent_host_support_1::agent_host::store::raw_log::scrub_frame;
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    ApprovalDecision, CanonicalRequestType, HookCompletedPayload, HookOutcome, HookStartedPayload, ProviderThreadTurnSnapshot,
    RequestOpenedPayload, RequestResolvedPayload, RuntimeContentStreamKind, RuntimeEvent, RuntimeEventBody, RuntimeEventRaw,
    RuntimePlanStep, RuntimePlanStepStatus, RuntimeSessionState, RuntimeTaskCompletedStatus, RuntimeThreadState, RuntimeTurnState,
    RuntimeWarningPayload, SessionStateChangedPayload, SlashCommand, SlashCommandInput, TaskCompletedPayload, TaskProgressPayload,
    ThreadMetadataUpdatedPayload, ThreadStateChangedPayload, ThreadTokenUsage, ThreadTokenUsageUpdatedPayload, ToolLifecycleItemType,
    TurnCompletedPayload, TurnPlanUpdatedPayload, UserInputQuestion, UserInputQuestionOption, UserInputRequestedPayload, UserInputResolvedPayload,
    non_negative_number,
};
use rt::{json, str16};
use serde_json::{Map, Value};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

pub use super::normalizer_state::{ACP_RAW_SOURCE, GrokEventStamp, GrokNormalizerDeps, XAI_RAW_SOURCE};

/// What a settled turn looks like once every source has been consulted.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct GrokTurnOutcome {
    pub stop_reason: Option<String>,
    pub usage: Option<XaiUsage>,
    pub context_tokens: Option<i64>,
    /// Grok's own reason for a `cancelled` stop: `"PermissionRejected"` (fixture 04) or `"MidTurnAbort"` (fixture 05), so a declined
    /// tool is distinguishable from a user Stop.
    pub cancellation_category: Option<String>,
}

/// The `_x.ai` `sessionUpdate` names this adapter knows. The last two are a goal run's other private traffic, read off 1.0.3 sessions
/// and named by the 1.0.34 binary (fixtures README observation 58).
const KNOWN_XAI_UPDATES: [&str; 24] = [
    "model_changed",
    "turn_completed",
    "response_completed",
    "tool_call_delta_chunk",
    "pending_interaction",
    "interaction_resolved",
    "hook_run_started",
    "hook_execution",
    "background_tasks",
    "auto_compact_completed",
    "last_turn_summary",
    "session_summary_generated",
    "task_backgrounded",
    "task_completed",
    "monitor_event",
    "subagent_spawned",
    "subagent_progress",
    "subagent_finished",
    "scheduled_task_created",
    "scheduled_task_fired",
    "scheduled_task_deleted",
    "goal_updated",
    "retry_state",
    "compaction_checkpoint",
];

/// What [`GrokNormalizer::stop_background_tasks`] says on the closing rows.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GrokStopNotes {
    /// On a shell's or a monitor's row, when its PROCESS outlives this end: a deploy, a restart or a crash ends the session without the
    /// user, and only the user's end sweeps the work (`GrokSession::stop`).
    pub left_running: Option<String>,
    /// On a live loop's row at such an end ("Ended when the agent host stopped."), which a bare "Stopped" read as the user's doing.
    pub ended: Option<String>,
}

/// What [`GrokNormalizer::request_opened`] writes.
#[derive(Clone, Debug)]
pub struct GrokRequestOpened {
    pub request_id: String,
    pub request_type: CanonicalRequestType,
    pub detail: String,
    /// The provider's `toolCall`, as it came.
    pub args: Value,
    pub raw: RuntimeEventRaw,
}

/// What [`GrokNormalizer::request_resolved`] writes.
#[derive(Clone, Debug)]
pub struct GrokRequestResolved {
    pub request_id: String,
    pub request_type: CanonicalRequestType,
    pub decision: ApprovalDecision,
    /// Nobody answered the card (a Stop, a steer, the session's stop, the exit), so ingestion writes the host's own "Request cancelled".
    pub withdrawn: bool,
}

/// The turn a question's rows ride: TS's `turnId?: string | null`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum RidingTurn {
    /// The turn open now, if any (TS's `undefined`).
    #[default]
    Open,
    /// None at all, whatever turn is open (TS's `null`).
    Turnless,
    Turn(String),
}

/// `string | null`, as the session stamps a question.
impl From<Option<String>> for RidingTurn {
    fn from(turn_id: Option<String>) -> Self {
        turn_id.map_or(Self::Turnless, Self::Turn)
    }
}

/// What [`GrokNormalizer::user_input_requested`] writes.
#[derive(Clone, Debug)]
pub struct GrokUserInputRequested {
    pub request_id: String,
    pub params: XaiAskUserQuestionParams,
    pub raw: RuntimeEventRaw,
    pub turn: RidingTurn,
}

/// Whose a frame of a session that is not the parent's is.
enum ChildRoute {
    Joined(Rc<ChildSession>),
    /// A child whose join still waits, by its lower-cased session id.
    Held(String),
}

/// The child a routed frame belongs to, asked for only when the frame must reach its agent. `None`: the invariant below broke.
type ChildOf<'a> = dyn FnMut() -> Option<Rc<ChildSession>> + 'a;

/// One session's normaliser. Every method takes `&self`, so the session and its prompt queue share it as an `Rc`. No event it returns
/// was emitted yet: the caller emits them, in order.
pub struct GrokNormalizer {
    /// What the normaliser's functions share: the work it tracks and the segmentation and plan-mode state around it. The fields below
    /// are the session-level readings only this class touches.
    state: GrokNormalizerState,
    /// What `session/load` replayed. Collected rather than emitted (see [`handle_session_update`](Self::handle_session_update)) so a
    /// thread whose timeline the host has never seen can still be reconstructed through `projectHistory`.
    history: RefCell<GrokHistoryCollector>,
    /// The provider's goal, live and replayed: the THREAD's goal (`thread.goal.updated`), never a roster row.
    goals: GrokGoalTracker,
    /// The open retry episode's last attempt; `None` when none is open.
    retry_attempt: Cell<Option<f64>>,
    hooks: RefCell<IndexMap<String, String>>,
    /// Slash commands, refreshed from `available_commands_update` (69, not 7).
    commands: RefCell<Vec<SlashCommand>>,
    current_mode_id: RefCell<Option<String>>,
    context_tokens: Cell<Option<i64>>,
    /// The model's window (fixtures README observation 14). The session owns the handshake that learns it and pushes it here, because
    /// **every** `thread.token-usage.updated` has to carry it: the client keeps only the LATEST such row, so a chunk-driven row without
    /// `max_tokens` erased the ring the session-level row had just drawn.
    context_window: Cell<Option<i64>>,
    /// The user's threshold for this process, a percentage; unset, the CLI's own applies and it never says which. The session sets it.
    pub auto_compact_percent: Cell<Option<i64>>,
    last_turn_usage: RefCell<Option<XaiUsage>>,
    last_response_usage: RefCell<Option<XaiUsage>>,
    /// Interactions the CLI resolved for a call `support_permission` makes it ask about.
    self_resolved_interactions: Cell<i64>,
    /// `session/request_permission`s the CLI sent us, carded or answered without a card: any one proves `support_permission` reached the
    /// CLI, so the interactions it resolves after our answer are not self-resolved.
    asked_requests: Cell<i64>,
    /// The CLI fires a `permission_denied` hook when the user declines a tool: the fallback discriminant for README 12's ambiguous
    /// `stopReason:"cancelled"` when no `prompt_complete` carried a `cancellationCategory`.
    permission_denied: Cell<bool>,
}

impl GrokNormalizer {
    /// `new GrokNormalizer(deps, sessionId)`. Draws one `uuid`, for its item ids.
    pub fn new(deps: GrokNormalizerDeps, session_id: &str) -> Self {
        let goals = GrokGoalTracker::new(GrokGoalTrackerOptions {
            known_goal: deps.known_goal.clone(),
            now: deps.now.clone().unwrap_or_else(|| Rc::new(rt::time::now_ms)),
            debug: deps.debug.clone(),
        });
        Self {
            state: create_normalizer_state(deps, session_id),
            history: RefCell::default(),
            goals,
            retry_attempt: Cell::default(),
            hooks: RefCell::default(),
            commands: RefCell::default(),
            current_mode_id: RefCell::default(),
            context_tokens: Cell::default(),
            context_window: Cell::default(),
            auto_compact_percent: Cell::default(),
            last_turn_usage: RefCell::default(),
            last_response_usage: RefCell::default(),
            self_resolved_interactions: Cell::default(),
            asked_requests: Cell::default(),
            permission_denied: Cell::default(),
        }
    }

    /// What this session knows of a background task's run.
    pub fn background_task_run(&self, task_id: &str) -> BackgroundTaskRun {
        background_tasks::background_task_run(&self.state, task_id)
    }

    // --- state ---

    /// The parent ACP session, once `session/new` (or the `session/load` request) names it; a blank id is ignored. Only what a child
    /// session's frames are is decided by session id: a frame of any other session is the parent's.
    pub fn bind_session(&self, session_id: &str) {
        let id = rt::str16::trim(session_id);
        if !id.is_empty() {
            *self.state.session_id.borrow_mut() = id.to_lowercase();
        }
    }

    /// Whose a frame is, if a `subagent_spawned` introduced its session.
    fn child_route_of(&self, session_id: Option<&Value>) -> Option<ChildRoute> {
        let key = session_id?.as_str()?.to_lowercase();
        if let Some(joined) = self.state.children.borrow().get(&key) {
            return Some(ChildRoute::Joined(joined.clone()));
        }
        held_spawn_named(&self.state, &key).map(|_| ChildRoute::Held(key))
    }

    /// How a frame of a child session is handled: `handle` gets the child the frame belongs to LAZILY. A child whose join still waits for
    /// its evidence ([`held_spawn_named`]) is decided only when a frame must be routed to its agent (a row) and then by the rule before
    /// the wait, the oldest open candidate; a frame that routes nothing (a hook, the child's own state) decides nothing, and its prompt
    /// is the evidence itself ([`child_prompt_chunk`]). What deciding it writes comes first.
    fn route(&self, route: ChildRoute, handle: impl FnOnce(&mut ChildOf<'_>) -> Option<Vec<RuntimeEvent>>) -> Vec<RuntimeEvent> {
        match route {
            ChildRoute::Joined(joined) => handle(&mut || Some(joined.clone())).unwrap_or_default(),
            ChildRoute::Held(key) => {
                let mut events = Vec::new();
                let handled = handle(&mut || {
                    events.extend(join_held_spawn(&self.state, &key, HeldSpawnCall::Oldest));
                    self.state.children.borrow().get(&key).cloned()
                });
                match handled {
                    Some(handled) => events.extend(handled),
                    // TS throws here. Deciding a held child always binds it, so nothing reaches this.
                    None => events.push(self.warning(format!("grok: held child session {key} was not bound when decided"), None, None)),
                }
                events
            }
        }
    }

    /// The CLI's slash commands, as it last listed them.
    pub fn slash_commands(&self) -> Vec<SlashCommand> {
        self.commands.borrow().clone()
    }

    pub fn mode_id(&self) -> Option<String> {
        self.current_mode_id.borrow().clone()
    }

    pub fn is_plan_mode_active(&self) -> bool {
        self.state.plan_mode_active.get()
    }

    /// The context's size in tokens, as last reported.
    pub fn context_size(&self) -> Option<i64> {
        self.context_tokens.get()
    }

    /// The window the session resolved. A `0`/absent reading clears nothing.
    pub fn set_context_window(&self, window: Option<i64>) {
        if let Some(window) = window.filter(|window| *window > 0) {
            self.context_window.set(Some(window));
        }
    }

    /// The meter payload every emission must carry, window included when known (`max_tokens`, else the resolved one).
    pub fn token_usage_payload(&self, used_tokens: i64, max_tokens: Option<i64>) -> ThreadTokenUsage {
        let window = max_tokens.or(self.context_window.get());
        ThreadTokenUsage {
            used_tokens,
            max_tokens: window,
            auto_compact_at_tokens: window
                .zip(self.auto_compact_percent.get())
                .map(|(window, percent)| rt::num::round_i64(window as f64 * percent as f64 / 100.0)),
            compacts_automatically: Some(true),
            ..Default::default()
        }
    }

    /// True when the CLI resolved approvals by itself and never asked us: the `[features] support_permission` symptom (observation 5).
    /// Read once a turn has settled so the adapter can warn exactly once.
    pub fn approvals_were_self_resolved(&self) -> bool {
        self.self_resolved_interactions.get() > 0 && self.asked_requests.get() == 0
    }

    /// A `session/request_permission` reached us, whether or not it raises a card.
    pub fn note_request_asked(&self) {
        self.asked_requests.set(self.asked_requests.get() + 1);
    }

    /// Every turn `session/load` replayed, as opaque `ThreadSnapshot` items.
    pub fn history_turns(&self) -> Vec<ProviderThreadTurnSnapshot> {
        self.history.borrow_mut().snapshot_turns()
    }

    /// The best usage block seen for the current turn, from any source.
    pub fn turn_usage(&self) -> Option<XaiUsage> {
        self.last_turn_usage.borrow().clone().or_else(|| self.last_response_usage.borrow().clone())
    }

    pub fn reset_turn_usage(&self) {
        self.last_turn_usage.take();
        self.last_response_usage.take();
    }

    /// True when this turn saw the CLI's `permission_denied` hook.
    pub fn saw_permission_denied(&self) -> bool {
        self.permission_denied.get()
    }

    /// A prompt is dispatched (a new turn, a CLI prompt's own turn, or a steer): open the assistant stream, and make sure the next
    /// prompt's text cannot land in the bubble a previous prompt left open. Left open, a steered reply streamed into the cancelled
    /// prompt's bubble, which keeps its first position, so the answer sat ABOVE the user's steer. A segment opened by a chunk that named
    /// its prompt stays open here: the next prompt's first chunk closes it, so a chunk the cancelled prompt flushes after the cancel
    /// still joins its own bubble. One with no prompt id to compare is closed now: the text-less `item.completed` returned.
    pub fn begin_turn(&self) -> Vec<RuntimeEvent> {
        let unnamed = self.state.active_assistant_prompt_id.borrow().is_none();
        let closed = if unnamed { close_assistant_segment(&self.state) } else { Vec::new() };
        self.state.assistant_updates_open.set(true);
        self.permission_denied.set(false);
        self.retry_attempt.set(None);
        self.reset_turn_usage();
        closed
    }

    /// The turn settled: close any open assistant bubble so the UI never keeps a dangling in-progress row, and stop accepting late
    /// chunks. A subagent's text or thinking riding the turn closes with it: ingestion ends every segment of a turn at its end, whoever
    /// owns it.
    ///
    /// A FOREGROUND subagent whose launching call is still open is NOT sent to the background here: the turn was cut by `session/cancel`,
    /// the CLI cancels the child with it, and its `subagent_finished {status: "cancelled"}` is what ends the run (fixture 23).
    pub fn end_turn(&self) -> Vec<RuntimeEvent> {
        self.state.assistant_updates_open.set(false);
        self.retry_attempt.set(None);
        let mut events = close_assistant_segment(&self.state);
        let ending = SegmentsOfTurn { turn_id: (self.state.deps.active_turn_id)() };
        for child in self.children() {
            events.extend(close_child_segments(&self.state, &child, Some(&ending)));
        }
        events
    }

    // --- ACP `session/update` ---

    /// One ACP `session/update` notification: `params`, a `SessionNotification` as it came.
    ///
    /// A REPLAY frame (`_meta.isReplay`) produces **no events at all**, a deliberate, declared deviation from README 27: the HOST owns
    /// the thread history (`events.ndjson`), so re-emitting the replayed rows would duplicate the timeline rather than restore it. They
    /// are collected instead, and a thread whose log is empty is rebuilt from them by `projectHistory` (`history.rs`). Only a
    /// replayed `goal_updated` is still read, for the goal it leaves (see [`handle_xai_notification`](Self::handle_xai_notification)).
    pub fn handle_session_update(&self, params: &Value) -> Vec<RuntimeEvent> {
        let meta = params.get("_meta");
        let update = params.get("update").unwrap_or(&Value::Null);
        if let Some(route) = self.child_route_of(params.get("sessionId")) {
            if is_replay_frame(meta) {
                return Vec::new();
            }
            return self.route(route, |child| self.child_session_update(child, update, params));
        }
        if is_replay_frame(meta) {
            if let Some(update) = update.as_object() {
                self.history.borrow_mut().observe_acp_update(update);
            }
            return Vec::new();
        }
        let mut events = Vec::new();
        if let Some(context_size) = context_tokens_of(meta).filter(|size| self.context_tokens.get() != Some(*size)) {
            self.context_tokens.set(Some(context_size));
            let raw = raw_frame(ACP_RAW_SOURCE, "session/update", serde_json::json!({ "_meta": meta }));
            events.push(self.token_usage_event(context_size, None, Some(&raw)));
        }
        events.extend(self.handle_update_body(update, params));
        events
    }

    /// `thread.token-usage.updated`.
    fn token_usage_event(&self, used_tokens: i64, max_tokens: Option<i64>, raw: Option<&RuntimeEventRaw>) -> RuntimeEvent {
        let usage = self.token_usage_payload(used_tokens, max_tokens);
        self.event(RuntimeEventBody::ThreadTokenUsageUpdated(ThreadTokenUsageUpdatedPayload { usage }), None, raw)
    }

    /// A `session/update` of the parent's. The match names every variant of the protocol, so a release that adds one is a compile error
    /// here, not a silent drop.
    fn handle_update_body(&self, body: &Value, params: &Value) -> Vec<RuntimeEvent> {
        match session_update_of(body) {
            // Dropped during live streaming by design: the host persisted the user's message before the provider ever saw it.
            SessionUpdate::UserMessageChunk(_) => Vec::new(),
            SessionUpdate::AgentMessageChunk(update) => {
                content_delta(&self.state, &update.content, RuntimeContentStreamKind::AssistantText, params)
            }
            SessionUpdate::AgentThoughtChunk(update) => {
                content_delta(&self.state, &update.content, RuntimeContentStreamKind::ReasoningText, params)
            }
            SessionUpdate::ToolCall(update) => tool_call(&self.state, &update, params, ToolCallFrame::ToolCall, None),
            SessionUpdate::ToolCallUpdate(update) => tool_call(&self.state, &update, params, ToolCallFrame::ToolCallUpdate, None),
            SessionUpdate::Plan(update) => {
                let plan = update.entries.iter().enumerate().map(|(index, entry)| {
                    let content = str16::trim(&entry.content);
                    RuntimePlanStep {
                        step: if content.is_empty() { format!("Step {}", index + 1) } else { content.to_owned() },
                        status: match entry.status {
                            PlanEntryStatus::Completed => RuntimePlanStepStatus::Completed,
                            PlanEntryStatus::InProgress => RuntimePlanStepStatus::InProgress,
                            _ => RuntimePlanStepStatus::Pending,
                        },
                    }
                });
                let payload = TurnPlanUpdatedPayload { plan: plan.collect(), ..Default::default() };
                let raw = raw_frame(ACP_RAW_SOURCE, "session/update", params.clone());
                vec![self.event(RuntimeEventBody::TurnPlanUpdated(payload), None, Some(&raw))]
            }
            SessionUpdate::AvailableCommandsUpdate(_) => {
                // The catalog GROWS as plugins load and arrives 2–4 times per session, so the LAST one wins rather than the first
                // (observation 20). Read off the frame: an input that names no hint is no input, which the typed one would blank.
                let text = |command: &Value, path: &[&str]| json::get_str(command, path).unwrap_or_default().to_owned();
                let listed = json::get(body, &["availableCommands"]).and_then(Value::as_array).into_iter().flatten();
                let commands = listed.filter(|command| command.is_object()).map(|command| SlashCommand {
                    name: text(command, &["name"]),
                    description: Some(text(command, &["description"])).filter(|description| !str16::trim(description).is_empty()),
                    input: json::get_str(command, &["input", "hint"]).map(|hint| SlashCommandInput { hint: hint.to_owned(), origin: rt::Origin::new() }),
                    origin: rt::Origin::new(),
                });
                *self.commands.borrow_mut() = commands.collect();
                Vec::new()
            }
            SessionUpdate::CurrentModeUpdate(update) => {
                let mode_id = str16::trim(&update.current_mode_id);
                self.state.plan_mode_active.set(mode_id == "plan");
                *self.current_mode_id.borrow_mut() = json::non_empty(Some(mode_id)).map(str::to_owned);
                Vec::new()
            }
            // The session reads its model from the handshake and `models/update`.
            SessionUpdate::ConfigOptionUpdate(_) => Vec::new(),
            SessionUpdate::SessionInfoUpdate(update) => {
                let title = update.title.flatten();
                let Some(title) = json::non_empty(title.as_deref().map(str16::trim)) else { return Vec::new() };
                let payload = ThreadMetadataUpdatedPayload { name: Some(title.to_owned()) };
                vec![self.event(RuntimeEventBody::ThreadMetadataUpdated(payload), None, None)]
            }
            // Defined by ACP 0.11.3 and never used by this CLI, which prefers `_meta`. Handled anyway so a later release is not a surprise.
            SessionUpdate::UsageUpdate(_) => self.usage_update(body),
            SessionUpdate::Unrecognized(_) => vec![self.unmapped_acp_update(body, false)],
        }
    }

    /// One `session/update` of a subagent's child session: the agent's own rows (its thinking, its words, its tool calls) owned by it and
    /// riding the turn live when each started. Never the parent's state: a child's `_meta.totalTokens` is its own context, not the
    /// thread's (the meter would jump to the child's size and back), and its catalog, mode, title and model are its session's, not the
    /// thread's.
    fn child_session_update(&self, child: &mut ChildOf<'_>, body: &Value, params: &Value) -> Option<Vec<RuntimeEvent>> {
        let state = &self.state;
        let raw = || raw_frame(ACP_RAW_SOURCE, "session/update", params.clone());
        Some(match session_update_of(body) {
            SessionUpdate::AgentMessageChunk(update) => child_text(state, &*child()?, &update.content, &raw()),
            SessionUpdate::AgentThoughtChunk(update) => child_reasoning(state, &*child()?, &update.content, &raw()),
            SessionUpdate::ToolCall(update) => tool_call(state, &update, params, ToolCallFrame::ToolCall, Some(&*child()?)),
            SessionUpdate::ToolCallUpdate(update) => tool_call(state, &update, params, ToolCallFrame::ToolCallUpdate, Some(&*child()?)),
            // The child's prompt, live (not a replay: fixture 15): the spawn call's `prompt` argument verbatim, which its `rawInput`
            // already holds. For a child whose launch is not decided yet it is the evidence that decides it, writing the start of an agent
            // of its own when it is no open call's prompt.
            SessionUpdate::UserMessageChunk(update) => match &update.content {
                ContentBlock::Text(block) => {
                    child_prompt_chunk(state, json::get_str(params, &["sessionId"]).unwrap_or_default(), &block.text)
                }
                _ => Vec::new(),
            },
            // The child session's own state. The thread's catalog, mode, model, title, context meter and plan are the parent's alone.
            SessionUpdate::AvailableCommandsUpdate(_)
            | SessionUpdate::CurrentModeUpdate(_)
            | SessionUpdate::ConfigOptionUpdate(_)
            | SessionUpdate::SessionInfoUpdate(_)
            | SessionUpdate::UsageUpdate(_)
            | SessionUpdate::Plan(_) => Vec::new(),
            SessionUpdate::Unrecognized(_) => vec![self.unmapped_acp_update(body, true)],
        })
    }

    /// The visible warning, which never ends an active turn, of a variant this build does not know.
    fn unmapped_acp_update(&self, body: &Value, child_session: bool) -> RuntimeEvent {
        let mut detail = Map::new();
        if let Some(name) = body.get("sessionUpdate") {
            detail.insert("sessionUpdate".to_owned(), scrub_frame(name, &[]));
        }
        if child_session {
            detail.insert("childSession".to_owned(), true.into());
        }
        self.warning("grok: unmapped ACP session/update variant".to_owned(), Some(detail), None)
    }

    fn warning(&self, message: String, detail: Option<Map<String, Value>>, raw: Option<&RuntimeEventRaw>) -> RuntimeEvent {
        let payload = RuntimeWarningPayload { message, detail: detail.map(Value::Object), ..Default::default() };
        self.event(RuntimeEventBody::RuntimeWarning(payload), None, raw)
    }

    fn usage_update(&self, update: &Value) -> Vec<RuntimeEvent> {
        let Some(used) = whole(update.get("used")) else { return Vec::new() };
        self.context_tokens.set(Some(used));
        // `update.size` wins when the CLI states it; otherwise the window the handshake resolved is still the truth, and dropping it here
        // would blank the ring on the next chunk.
        let max = whole(update.get("size")).filter(|size| *size > 0);
        vec![self.token_usage_event(used, max, None)]
    }

    /// The plan the agent last wrote, for an `exit_plan_mode` with no content.
    pub fn last_plan_markdown(&self) -> Option<String> {
        self.state.last_proposed_plan.borrow().as_ref().map(|plan| plan.markdown.clone()).filter(|markdown| !markdown.is_empty())
    }

    pub fn clear_plan_fallback(&self) {
        self.state.last_proposed_plan.take();
        self.state.plan_mode_active.set(false);
    }

    // --- the private channel ---

    /// `_x.ai/session_notification` (live) and `_x.ai/session/update` (replay), and the methods of their own that carry the same
    /// envelope: `params`, `{sessionId, update, _meta}` as it came. **Both names must be registered**: an adapter that knows only the
    /// first silently loses the replayed `turn_completed`, `hook_execution` and usage rows (observation 10).
    pub fn handle_xai_notification(&self, method: &str, params: &Value) -> Vec<RuntimeEvent> {
        let update = params.get("update").and_then(Value::as_object);
        let Some((update, name)) = update.and_then(|update| Some((update, update.get("sessionUpdate")?.as_str()?))) else {
            return vec![self.warning(format!("grok: {method} without an update body"), None, None)];
        };
        let replayed = is_replay_frame(params.get("_meta"));
        if let Some(route) = self.child_route_of(params.get("sessionId")) {
            if replayed {
                return Vec::new();
            }
            return self.route(route, |child| self.child_xai_update(child, method, name, update, params));
        }
        if replayed {
            // Replay is history the HOST already holds for a thread it has seen; for one it has not, `project_grok_history` rebuilds it
            // from here.
            self.history.borrow_mut().observe_xai_update(update);
            if name == "goal_updated" {
                // A replayed goal is the past. It is remembered as the provider's state and compared ONCE, by
                // `reconcile_goal`, when the load has completed, never emitted as it arrives.
                self.goals.replayed(update);
            }
            return Vec::new();
        }
        self.handle_xai_update(method, name, update, params)
    }

    /// A usage block it cannot read leaves the one before.
    fn note_turn_usage(&self, update: &Map<String, Value>) {
        if let Some(usage) = parse_xai_usage(update.get("usage")) {
            *self.last_turn_usage.borrow_mut() = Some(usage);
        }
    }

    fn handle_xai_update(
        &self,
        method: &str,
        name: &str,
        update: &Map<String, Value>,
        params: &Value,
    ) -> Vec<RuntimeEvent> {
        let state = &self.state;
        let raw = || raw_frame(XAI_RAW_SOURCE, method, params.clone());
        match name {
            // Its `reasoning_effort` says `"high"` whatever the launch asked for: no confirmation of anything.
            "model_changed" => Vec::new(),
            "turn_completed" => {
                self.note_turn_usage(update);
                Vec::new()
            }
            "response_completed" => {
                if let Some(usage) = parse_response_completed_usage(update.get("usage")) {
                    *self.last_response_usage.borrow_mut() = Some(usage);
                }
                Vec::new()
            }
            // Streaming tool ARGUMENTS, several per call. The `tool_call` frame that follows carries the same information assembled;
            // emitting these would flood the bus for nothing.
            "tool_call_delta_chunk" | "pending_interaction" => Vec::new(),
            "interaction_resolved" => {
                // With `support_permission` off the agent resolves its own interaction and never asks us (observation 5), as it always does
                // for a tool it does not gate (observations 7, 33). Only a call the captures show it asking about counts, so the adapter can
                // warn once per session.
                let tools = state.tools.borrow();
                let call = text_argument(Some(update), "tool_call_id").and_then(|call_id| tools.get(call_id));
                if call.is_some_and(|call| call.item_type == ToolLifecycleItemType::FileChange || call.spawns_subagent || call.uses_tool) {
                    self.self_resolved_interactions.set(self.self_resolved_interactions.get() + 1);
                }
                Vec::new()
            }
            "hook_run_started" => {
                let event = hook_event_of(update);
                if event == "permission_denied" {
                    self.permission_denied.set(true);
                }
                let hook_id = (state.deps.uuid)();
                self.hooks.borrow_mut().insert(hook_key(&event, update), hook_id.clone());
                let hook_name = match update.get("tool_name").and_then(Value::as_str) {
                    None => event.clone(),
                    Some(tool) => format!("{event} ({tool})"),
                };
                let payload = HookStartedPayload { hook_id, hook_name, hook_event: event };
                vec![self.event(RuntimeEventBody::HookStarted(payload), None, Some(&raw()))]
            }
            "hook_execution" => {
                let started = self.hooks.borrow_mut().shift_remove(&hook_key(&hook_event_of(update), update));
                let hook_id = started.unwrap_or_else(|| (state.deps.uuid)());
                let runs = update.get("runs").and_then(Value::as_array).into_iter().flatten();
                let runs: Vec<&Value> = runs.filter(|run| run.is_object()).collect();
                let failed = runs.iter().any(|run| json::get_str(run, &["status", "status"]) != Some("success"));
                let mut payload = HookCompletedPayload::new(hook_id, if failed { HookOutcome::Error } else { HookOutcome::Success });
                if failed {
                    let errors: Vec<&str> =
                        runs.iter().filter_map(|run| json::non_empty(json::get_str(run, &["status", "error"]))).collect();
                    payload.stderr = Some(errors.join("\n"));
                }
                vec![self.event(RuntimeEventBody::HookCompleted(payload), None, Some(&raw()))]
            }
            "background_tasks" => self.background_tasks(update, &raw(), &PARENT_SCOPE),
            "auto_compact_completed" => {
                let after = whole(update.get("tokens_after"));
                let mut payload = ThreadStateChangedPayload::new(RuntimeThreadState::Compacted);
                payload.before_tokens = whole(update.get("tokens_before"));
                payload.after_tokens = after;
                let mut events = vec![self.event(RuntimeEventBody::ThreadStateChanged(payload), None, Some(&raw()))];
                if let Some(after) = after.filter(|after| *after > 0) {
                    // `/compact` streams no chunk and answers a context size of 0, so this is the only reading of what it left.
                    self.context_tokens.set(Some(after));
                    events.push(self.token_usage_event(after, None, Some(&raw())));
                }
                events
            }
            // The model's own one-line recap. `session_info_update` already carries the title; there is no runtime event for a turn summary
            // and inventing one would put model prose in the timeline twice.
            "last_turn_summary" | "session_summary_generated" => Vec::new(),
            "task_backgrounded" => task_backgrounded(state, update, &raw(), &PARENT_SCOPE),
            "task_completed" => task_completed(state, update, &raw()),
            "monitor_event" => monitor_event(state, update, &raw()),
            "subagent_spawned" => subagent_spawned(state, update, &raw()),
            "subagent_progress" => subagent_progress(state, update, &raw()),
            "subagent_finished" => subagent_finished(state, update, &raw()),
            "scheduled_task_created" | "scheduled_task_fired" | "scheduled_task_deleted" => scheduled_task(state, update, &raw()),
            "goal_updated" => {
                // The whole goal, on every change and whenever its counters move. Whatever method carried it (a frame that is
                // not a replay is live) it becomes at most one goal row, never a warning.
                let payload = self.goals.live(update);
                payload.map(|payload| self.event(RuntimeEventBody::ThreadGoalUpdated(payload), None, Some(&raw()))).into_iter().collect()
            }
            "retry_state" => self.retry_state(update, raw).into_iter().collect(),
            // The CLI's own rewind checkpoint at the compaction boundary, written 1–36 ms BEFORE `auto_compact_completed`, which carries the
            // boundary itself (observation 58). A row here would mark one compaction twice.
            "compaction_checkpoint" => Vec::new(),
            _ => vec![self.unmapped_xai_update(method, name, false, &raw())],
        }
    }

    /// One private-channel frame of a subagent's child session. Its background work is the agent's own ([`TaskScope`]); its turn end closes
    /// the agent's open segments. The rest is the child session's own bookkeeping (its usage, hooks, interactions, model, summaries and
    /// compaction) which must never become the parent's: a child's `turn_completed` usage is not the thread's turn (it replaced the
    /// parent's), a child's `permission_denied` hook is not the parent's decline, and a hook row has no owner to carry (ingestion stamps
    /// none), so a child's would land in the parent timeline.
    fn child_xai_update(
        &self,
        child: &mut ChildOf<'_>,
        method: &str,
        name: &str,
        update: &Map<String, Value>,
        params: &Value,
    ) -> Option<Vec<RuntimeEvent>> {
        let state = &self.state;
        let raw = || raw_frame(XAI_RAW_SOURCE, method, params.clone());
        let scope = |child: &ChildSession| TaskScope { session: child.session_id.clone(), owner: Some(child.task_id.clone()) };
        Some(match name {
            "turn_completed" => close_child_segments(state, &*child()?, None),
            "background_tasks" => {
                let scope = scope(&*child()?);
                self.background_tasks(update, &raw(), &scope)
            }
            "task_backgrounded" => {
                let scope = scope(&*child()?);
                task_backgrounded(state, update, &raw(), &scope)
            }
            "task_completed" => task_completed(state, update, &raw()),
            "monitor_event" => monitor_event(state, update, &raw()),
            // Not captured from a child: a fire's own subagent is told it may delete its loop, and the scheduler knows it by its task id
            // alone.
            "scheduled_task_created" | "scheduled_task_fired" | "scheduled_task_deleted" => scheduled_task(state, update, &raw()),
            known if KNOWN_XAI_UPDATES.contains(&known) && known != "goal_updated" => Vec::new(),
            _ => vec![self.unmapped_xai_update(method, name, true, &raw())],
        })
    }

    fn unmapped_xai_update(&self, method: &str, name: &str, child_session: bool, raw: &RuntimeEventRaw) -> RuntimeEvent {
        let mut detail = Map::from_iter([("sessionUpdate".to_owned(), Value::from(name))]);
        if child_session {
            detail.insert("childSession".to_owned(), true.into());
        }
        self.warning(format!("grok: unmapped {method} update"), Some(detail), Some(raw))
    }

    /// Once the session is up, the provider's goal against the goal the thread shows. At most one
    /// `thread.goal.updated`, live. A fresh session has no goal; a load that replayed no goal row is no evidence of anything
    /// (`GrokGoalTracker::reconcile`).
    pub fn reconcile_goal(&self, opened: GrokSessionOpened) -> Vec<RuntimeEvent> {
        let payload = self.goals.reconcile(opened);
        payload.map(|payload| self.event(RuntimeEventBody::ThreadGoalUpdated(payload), None, None)).into_iter().collect()
    }

    // --- background tasks ---

    /// One `background_tasks` snapshot. One whose `tasks` is not a list says nothing about any task: a warning.
    fn background_tasks(&self, update: &Map<String, Value>, raw: &RuntimeEventRaw, scope: &TaskScope) -> Vec<RuntimeEvent> {
        let listed = match update.get("tasks") {
            None | Some(Value::Null) => &[][..],
            Some(Value::Array(tasks)) => tasks,
            Some(_) => {
                let detail = Map::from_iter([("sessionUpdate".to_owned(), Value::from("background_tasks"))]);
                return vec![self.warning("grok: a background_tasks listing whose tasks are not a list".to_owned(), Some(detail), Some(raw))];
            }
        };
        let tasks: Vec<XaiBackgroundTask> = listed.iter().filter(|task| task.is_object()).filter_map(|task| json::from_ref(task).ok()).collect();
        fold_background_tasks(&self.state, &tasks, raw, scope)
    }

    /// The monitors a wake carries lines of, re-armed as its turn opens. A monitor's line arrives just BEFORE the wake it causes (fixture
    /// 20), so the liveness registry's turn-boundary sweep read the monitor as silent through that wake and dropped it at its end, and a
    /// code-only deploy stopped waiting for it between lines. One status-less `task.progress` per live monitor the wake names, carrying
    /// its latest line. Only the monitors the wake names: re-arming every live monitor at every wake would let unrelated wakes hold a
    /// silent one forever.
    pub fn rearm_monitors(&self, task_ids: &[String]) -> Vec<RuntimeEvent> {
        let mut events = Vec::new();
        for task_id in task_ids {
            let Some(track) = self.state.tasks.borrow().get(task_id).cloned() else { continue };
            let (payload, turn_id) = {
                let track = track.borrow();
                if track.task_type != BackgroundTaskType::Monitor {
                    continue;
                }
                let linkage = shell_linkage(task_id, &track);
                let description = linkage.title.clone().unwrap_or_default();
                let summary = track.last_line.clone();
                (TaskProgressPayload { linkage, task_id: task_id.clone(), description, summary, ..Default::default() }, track.turn_id.clone())
            };
            events.push(self.event(RuntimeEventBody::TaskProgress(payload), turn_id.as_deref(), None));
        }
        events
    }

    /// Close every live background task and every live subagent. Called before `session.exited`, on the session's stop and on a
    /// session-scoped Stop, because a running state must never outlive its process, and because a background run's own end shows
    /// only when the CLI reports it. The session closes the open calls FIRST ([`fail_open_tools`](Self::fail_open_tools)): calls before
    /// tasks, as every adapter's teardown orders them.
    ///
    /// These are the adapter's own ends, not the CLI's: a session-scoped Stop's `session/cancel` cancels a background subagent while a
    /// background shell runs on, and on past the CLI's own exit (fixture 21), so a later report that a task still runs counts it live
    /// again. The session's goal is no row of its own: the thread's goal stays as the provider last reported it, and the next session's
    /// [`reconcile_goal`](Self::reconcile_goal) compares.
    pub fn stop_background_tasks(&self, notes: GrokStopNotes) -> Vec<RuntimeEvent> {
        let GrokStopNotes { left_running, ended } = notes;
        // A child whose launch is not decided yet is decided first, by the rule before the wait: its run is ended with its agent, and a later
        // frame of its finds the agent it joined, never a candidate this stop closed.
        let mut events = join_held_spawns(&self.state);
        // Shells and monitors first: a subagent's own ones are closed with the rest, so its end below leaves none to count on its own.
        let tasks: Vec<_> = self.state.tasks.borrow().iter().map(|(task_id, track)| (task_id.clone(), track.clone())).collect();
        for (task_id, track) in tasks {
            end_shell(&self.state, &task_id, TaskEndSource::Adapter);
            let (linkage, turn_id) = {
                let track = track.borrow();
                (shell_linkage(&task_id, &track), track.turn_id.clone())
            };
            let payload = TaskCompletedPayload {
                linkage,
                // Its process outlives this end (a deploy, a restart, a crash): the row says so rather than reading stopped for work that
                // runs, marked as the adapter's note, the one summary a stopped shell's roster row shows.
                summary: left_running.clone(),
                left_running: left_running.as_ref().map(|_| true),
                ..TaskCompletedPayload::new(task_id, RuntimeTaskCompletedStatus::Stopped)
            };
            events.push(self.event(RuntimeEventBody::TaskCompleted(payload), turn_id.as_deref(), None));
        }
        // A loop lives in the CLI's process: its exit ends it (a loop made `durable` would be the CLI's to bring back, not captured). After a
        // Stop that leaves the process up (whether its `session/cancel` stops a loop is not captured) the CLI's later fires note themselves
        // on the ended row, and only the CLI re-creating it opens a new run (`scheduled_task`).
        let loops: Vec<_> = self.state.loops.borrow().values().cloned().collect();
        for track in loops {
            if std::mem::replace(&mut track.borrow_mut().live, false) {
                events.push(loop_completed(&self.state, &track, RuntimeTaskCompletedStatus::Stopped, ended.clone(), None));
            }
        }
        let subagents: Vec<_> = self.state.subagents.borrow().values().cloned().collect();
        for track in subagents {
            let owner = {
                let track = track.borrow();
                if !track.live {
                    continue;
                }
                self.state.subagent_launches.borrow().get(&track.owner).cloned()
            };
            if let Some(owner) = owner {
                owner.settled.set(true);
            }
            let (status, by) = (RuntimeTaskCompletedStatus::Stopped, TaskEndSource::Adapter);
            events.extend(close_subagent(&self.state, &track, status, by, None, None, None));
        }
        events
    }

    /// Every live tool call, failed (the parent's and every subagent's, each on its own turn and under its owner), then every open bubble
    /// and thinking block. Same rule as [`stop_background_tasks`](Self::stop_background_tasks), for the item rows, and run before it.
    pub fn fail_open_tools(&self, reason: &str) -> Vec<RuntimeEvent> {
        let mut events = join_held_spawns(&self.state);
        for (tool_call_id, track) in self.open_tools() {
            events.extend(fail_tool(&self.state, &tool_call_id, &track, reason));
        }
        events.extend(close_assistant_segment(&self.state));
        for child in self.children() {
            events.extend(close_child_segments(&self.state, &child, None));
        }
        events
    }

    /// The calls a `session/cancel` cut: every open PARENT call, failed with the reason and remembered as the adapter's end. After the
    /// cancel the CLI answers none of them (fixtures 05, 23 and 31), so left open each read in progress for good. A background launch is
    /// no open call: its call answers at once and the WORK runs on. A subagent's own calls are not the prompt's either: a cut foreground
    /// child's close with its run when `subagent_finished` comes, a background child's outlive the turn. A cut spawn no
    /// `subagent_spawned` joined never had a child: its agent ends here, `stopped`.
    pub fn cut_turn_calls(&self, reason: &str) -> Vec<RuntimeEvent> {
        // A spawn a child's `subagent_spawned` may explain has a child: decided first (the oldest open candidate, the rule before the wait),
        // so only the calls no child took end "Stopped before it started.".
        let mut events = join_held_spawns(&self.state);
        for (tool_call_id, track) in self.open_tools() {
            if track.owned.is_none() {
                events.extend(fail_tool(&self.state, &tool_call_id, &track, reason));
                // A spawn cut before the CLI spawned its child: its agent never started, and nothing will ever end it but this.
                events.extend(cut_unspawned_launch(&self.state, &tool_call_id));
            }
        }
        events
    }

    /// The live calls, copied out of the state.
    fn open_tools(&self) -> Vec<(String, Rc<ToolTrack>)> {
        self.state.tools.borrow().iter().map(|(tool_call_id, track)| (tool_call_id.clone(), track.clone())).collect()
    }

    /// The child sessions, copied out of the state.
    fn children(&self) -> Vec<Rc<ChildSession>> {
        self.state.children.borrow().values().cloned().collect()
    }

    // --- retries ---

    /// `retry_state`: the CLI retrying a failed model request, attempt `n` of `max_retries` (15). Claude's `api_retry` precedent: a transport
    /// retry is a heartbeat, never a timeline row and never a warning. So it is `session.state.changed {running}`, which ingestion folds into
    /// the state the turn already has (nothing is written) while the host's turn watchdog sees the activity. ONE per retry episode: an
    /// episode is one request's attempts and ends when a later frame restarts the count. Between turns it is nothing: an idle session must
    /// not read as running, and a background agent's failure reports itself when it ends. The parent's only: a child session's retry is its
    /// own request's, and its liveness rides `subagent_progress` (fixtures README observation 58).
    fn retry_state(&self, update: &Map<String, Value>, raw: impl FnOnce() -> RuntimeEventRaw) -> Option<RuntimeEvent> {
        let turn_id = (self.state.deps.active_turn_id)()?;
        let attempt = non_negative_number(update.get("attempt")).unwrap_or(1.0);
        let fresh = self.retry_attempt.replace(Some(attempt)).is_none_or(|last| attempt <= last);
        if !fresh {
            return None;
        }
        let max = non_negative_number(update.get("max_retries")).map(|max| format!("/{}", rt::num::to_string(max))).unwrap_or_default();
        let mut payload = SessionStateChangedPayload::new(RuntimeSessionState::Running);
        payload.reason = Some(format!("retry_state:{}{max}", rt::num::to_string(attempt)));
        payload.detail = text_argument(Some(update), "reason").map(|reason| serde_json::json!({ "reason": reason }));
        Some(self.event(RuntimeEventBody::SessionStateChanged(payload), Some(&turn_id), Some(&raw())))
    }

    // --- requests ---

    /// `session/request_permission` → `request.opened`. Never dismissible: it blocks the agent's JSON-RPC response until it is answered.
    /// `options` is deliberately ABSENT: the UI then shows the canonical four buttons, and `select_permission_option_id`
    /// translates the chosen decision back into Grok's own option id; forwarding the provider's list would expose "always allow" only
    /// when Grok happened to offer it and would defeat the adapter's session-grant emulation.
    pub fn request_opened(&self, input: GrokRequestOpened) -> RuntimeEvent {
        let mut payload = RequestOpenedPayload::new(input.request_type, false);
        payload.detail = Some(input.detail);
        payload.args = Some(input.args);
        let mut event = self.event(RuntimeEventBody::RequestOpened(payload), None, Some(&input.raw));
        event.base.request_id = Some(input.request_id);
        event
    }

    /// `request.resolved`.
    pub fn request_resolved(&self, input: GrokRequestResolved) -> RuntimeEvent {
        let mut payload = RequestResolvedPayload::new(input.request_type);
        payload.decision = Some(input.decision);
        payload.withdrawn = input.withdrawn;
        let mut event = self.event(RuntimeEventBody::RequestResolved(payload), None, None);
        event.base.request_id = Some(input.request_id);
        event
    }

    /// `_x.ai/ask_user_question` → `user-input.requested`. The turn its rows ride is stamped once by the session so the request and its
    /// resolution agree (`GrokSession::question_turn_id`). The question carries no `id` on this CLI, so its text is the key, as it is of
    /// the answer map.
    pub fn user_input_requested(&self, input: GrokUserInputRequested) -> RuntimeEvent {
        let questions = input.params.questions.into_iter().map(|question| {
            let mut options: Vec<UserInputQuestionOption> = question
                .options
                .into_iter()
                .map(|option| UserInputQuestionOption {
                    description: option.description.unwrap_or_else(|| option.label.clone()),
                    label: option.label,
                    ..Default::default()
                })
                .collect();
            if options.is_empty() {
                options.push(UserInputQuestionOption {
                    label: "OK".to_owned(),
                    description: "Continue".to_owned(),
                    ..Default::default()
                });
            }
            UserInputQuestion {
                // The question carries NO `id` on this CLI, so the text is the only key that can work, and it is also the key the answer map
                // uses.
                id: question.id.unwrap_or_else(|| question.question.clone()),
                header: "Question".to_owned(),
                question: question.question,
                multi_select: Some(question.multi_select == Some(Some(true))),
                options,
                origin: rt::Origin::ordered(&["id", "header", "question", "multiSelect"]),
                ..Default::default()
            }
        });
        let payload = UserInputRequestedPayload { questions: questions.collect(), dismissible: false, ..Default::default() };
        self.question_event(RuntimeEventBody::UserInputRequested(payload), &input.request_id, &input.turn, Some(&input.raw))
    }

    /// `user-input.resolved`. `withdrawn`: nobody answered the question ("Question cancelled"), as for an approval.
    pub fn user_input_resolved(&self, request_id: &str, answers: Map<String, Value>, turn: &RidingTurn, withdrawn: bool) -> RuntimeEvent {
        let payload = UserInputResolvedPayload { answers, withdrawn };
        self.question_event(RuntimeEventBody::UserInputResolved(payload), request_id, turn, None)
    }

    /// A question's row, on the turn given; with [`RidingTurn::Turnless`] on none at all, whatever turn is open.
    fn question_event(&self, body: RuntimeEventBody, request_id: &str, turn: &RidingTurn, raw: Option<&RuntimeEventRaw>) -> RuntimeEvent {
        let mut event = match turn {
            RidingTurn::Turn(turn_id) => self.event(body, Some(turn_id), raw),
            RidingTurn::Open | RidingTurn::Turnless => self.event(body, None, raw),
        };
        if *turn == RidingTurn::Turnless {
            event.base.turn_id = None;
        }
        event.base.request_id = Some(request_id.to_owned());
        event
    }

    // --- turns ---

    /// `turn.completed`, from whichever sources settled the turn.
    pub fn turn_completed(&self, turn_id: &str, outcome: &GrokTurnOutcome, error_message: Option<&str>) -> RuntimeEvent {
        // "Did THIS turn have subagents?" (Codex's rule): a live agent from an earlier turn is not this turn's, and a background shell is no
        // subagent.
        let has_subagents = self.state.last_subagent_turn_id.borrow().as_deref() == Some(turn_id);
        let mut payload = TurnCompletedPayload::new(turn_state_from_outcome(outcome, error_message));
        payload.stop_reason = Some(outcome.stop_reason.clone());
        payload.token_usage = Some(turn_token_usage(outcome.usage.as_ref(), has_subagents));
        payload.total_cost_usd = outcome.usage.as_ref().and_then(|usage| usage.cost_usd_ticks).map(|ticks| ticks as f64 / 1_000_000_000.0);
        payload.error_message = error_message.map(str::to_owned);
        self.event(RuntimeEventBody::TurnCompleted(payload), Some(turn_id), None)
    }

    // --- helpers ---

    /// An event of any arm of the union with the shared envelope, on `turn_id`, else on the turn live now, if any.
    pub fn event(&self, body: RuntimeEventBody, turn_id: Option<&str>, raw: Option<&RuntimeEventRaw>) -> RuntimeEvent {
        normalizer_state::event(&self.state, body, turn_id, raw)
    }
}

/// A `session/update` body, typed. One whose fields do not read is an unknown one: a warning, never a loss.
fn session_update_of(body: &Value) -> SessionUpdate {
    // Serde takes a number in the tag for a variant's position.
    let named = body.get("sessionUpdate").is_some_and(Value::is_string);
    let read = named.then(|| json::from_ref(body).ok()).flatten();
    let mut update = read.unwrap_or_else(|| SessionUpdate::Unrecognized(body.clone()));
    if let SessionUpdate::UserMessageChunk(chunk) | SessionUpdate::AgentMessageChunk(chunk) | SessionUpdate::AgentThoughtChunk(chunk) = &mut update
        && json::get_str(body, &["content", "type"]).is_none()
    {
        chunk.content = ContentBlock::default();
    }
    update
}

/// A hook frame's `event_name`, `"hook"` without one.
fn hook_event_of(update: &Map<String, Value>) -> String {
    update.get("event_name").and_then(Value::as_str).unwrap_or("hook").to_owned()
}

/// What pairs a hook's start with its end: the event and the tool.
fn hook_key(event: &str, update: &Map<String, Value>) -> String {
    let tool = update.get("tool_name").and_then(Value::as_str).unwrap_or_default();
    format!("{event}:{tool}")
}

/// A token count.
fn whole(value: Option<&Value>) -> Option<i64> {
    json::num(value?).map(|count| count as i64)
}

/// Grok's `stopReason: "cancelled"` is ambiguous: ACP reserves it for "the client sent `session/cancel`", and this CLI also uses it for "the
/// user declined a tool" (observation 12). Mapping it straight onto the Stop button would label a declined approval as an interrupt.
///
/// `cancellationCategory` on `_x.ai/session/prompt_complete` disambiguates them exactly: `"PermissionRejected"` vs `"MidTurnAbort"`
/// (observation 32). When the category is absent, the session sets it from the `permission_denied` hook.
fn turn_state_from_outcome(outcome: &GrokTurnOutcome, error_message: Option<&str>) -> RuntimeTurnState {
    if error_message.is_some() {
        return RuntimeTurnState::Failed;
    }
    match outcome.stop_reason.as_deref() {
        Some("cancelled") if outcome.cancellation_category.as_deref() == Some("PermissionRejected") => RuntimeTurnState::Cancelled,
        Some("cancelled") => RuntimeTurnState::Interrupted,
        Some("refusal") => RuntimeTurnState::Cancelled,
        _ => RuntimeTurnState::Completed,
    }
}

#[cfg(test)]
#[path = "goal_test.rs"]
mod goal_test;

#[cfg(test)]
#[path = "normalize_frames_test.rs"]
mod normalize_frames_test;
