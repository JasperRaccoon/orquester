//! Port of apps/daemon/src/agent-host/adapters/grok/normalize.ts
//!
//! Grok adapter: provider frames → the §4.2 runtime event union.
//!
//! Ported from T3 Code (MIT): `apps/server/src/provider/acp/AcpRuntimeModel.ts` (the `session/update` switch),
//! `apps/server/src/provider/acp/AcpCoreRuntimeEvents.ts` (normalised → runtime events) and
//! `apps/server/src/provider/Layers/GrokAdapter.ts` (the notification pump).
//!
//! This module is **deliberately transport-free**: it takes decoded frames and returns events, so a replay test can feed it a recorded
//! `.ndjson` and assert the emitted sequence without a child process (§9). Everything stateful it needs lives on the instance.
//!
//! [`GrokNormalizer`] is the class the session and the tests drive, and the frame routing: the ACP `session/update` switch and the
//! private channel's, a subagent's child session's frames included. What a frame does to the work the normaliser tracks is in the module
//! for its concern: `segments.rs`, `tool_calls.rs`, `subagents.rs`, `background_tasks.rs`, `loops.rs`. The session's goal is the
//! thread's goal: `GrokGoalTracker` (`goal.rs`, goals §6.3), which this one holds, as it holds the replayed history.
//!
//! §10's rule: every unrecognised `sessionUpdate`, ACP's or the vendor's, emits `runtime.warning`, which never ends an active turn.
use super::background_tasks::{self, BackgroundTaskRun};
use super::history::GrokHistoryCollector;
use super::normalizer_state::{self, GrokNormalizerState, create_normalizer_state};
use indexmap::IndexMap;
use orq_adapter_grok_1::agent_host::adapters::grok::acp::generated::xai::{XaiAskUserQuestionParams, XaiUsage};
use orq_adapter_grok_1::agent_host::adapters::grok::goal::{GrokGoalTracker, GrokGoalTrackerOptions, GrokSessionOpened};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    ApprovalDecision, CanonicalRequestType, ProviderThreadTurnSnapshot, RuntimeEvent, RuntimeEventBody, RuntimeEventRaw, SlashCommand,
    ThreadTokenUsage,
};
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
    /// tool is distinguishable from a user Stop without inferring it from the `permission_denied` hook or from "no cancel was sent".
    pub cancellation_category: Option<String>,
    pub cancellation_reason: Option<String>,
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

/// One session's normaliser. Every method takes `&self`, so the session and its prompt queue share it as an `Rc`. No event it returns
/// was emitted yet: the caller emits them, in order.
pub struct GrokNormalizer {
    /// What the normaliser's functions share: the work it tracks and the segmentation and plan-mode state around it. The fields below
    /// are the session-level readings only this class touches.
    state: GrokNormalizerState,
    /// What `session/load` replayed. Collected rather than emitted (see [`handle_session_update`](Self::handle_session_update)) so a
    /// thread whose timeline the host has never seen can still be reconstructed through `projectHistory` (E6).
    history: RefCell<GrokHistoryCollector>,
    /// The provider's goal, live and replayed (goals §6.3): the THREAD's goal (`thread.goal.updated`), never a roster row.
    goals: GrokGoalTracker,
    /// The open retry episode's last attempt; `None` when none is open.
    retry_attempt: Cell<Option<f64>>,
    hooks: RefCell<IndexMap<String, String>>,
    /// Slash commands, refreshed from `available_commands_update` (69, not 7).
    commands: RefCell<Vec<SlashCommand>>,
    current_model_id: RefCell<Option<String>>,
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
    /// Counts the `pending_interaction`s that were resolved with no request of ours.
    self_resolved_interactions: Cell<i64>,
    /// `session/request_permission`s the CLI sent us, carded or answered without a card: any one proves `support_permission` reached the
    /// CLI, so the interactions it resolves after our answer are not self-resolved.
    asked_requests: Cell<i64>,
    /// The CLI fires a `permission_denied` hook when the user declines a tool: the fallback discriminant for README 12's ambiguous
    /// `stopReason:"cancelled"` when no `prompt_complete` carried a `cancellationCategory` (R4 #9).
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
            current_model_id: RefCell::default(),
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

    /// The CLI's slash commands, as it last listed them.
    pub fn slash_commands(&self) -> Vec<SlashCommand> {
        self.commands.borrow().clone()
    }

    pub fn model_id(&self) -> Option<String> {
        self.current_model_id.borrow().clone()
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
        todo!()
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
        todo!()
    }

    /// The turn settled: close any open assistant bubble so the UI never keeps a dangling in-progress row, and stop accepting late
    /// chunks. A subagent's text or thinking riding the turn closes with it: ingestion ends every segment of a turn at its end, whoever
    /// owns it.
    ///
    /// A FOREGROUND subagent whose launching call is still open is NOT sent to the background here: the turn was cut by `session/cancel`,
    /// the CLI cancels the child with it, and its `subagent_finished {status: "cancelled"}` is what ends the run (fixture 23).
    pub fn end_turn(&self) -> Vec<RuntimeEvent> {
        todo!()
    }

    // --- ACP `session/update` ---

    /// One ACP `session/update` notification: `params`, a `SessionNotification` as it came.
    ///
    /// A REPLAY frame (`_meta.isReplay`) produces **no events at all**, a deliberate, declared deviation from README 27: the HOST owns
    /// the thread history (`events.ndjson`), so re-emitting the replayed rows would duplicate the timeline rather than restore it. They
    /// are collected instead, and a thread whose log is empty is rebuilt from them by `projectHistory` (`history.rs`). A replayed
    /// `turn_completed` is still read for its usage block, and a replayed `goal_updated` for the goal it leaves (see
    /// [`handle_xai_notification`](Self::handle_xai_notification)); nothing else is.
    pub fn handle_session_update(&self, params: &Value) -> Vec<RuntimeEvent> {
        todo!()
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
        todo!()
    }

    /// Goals §6.3 item 4: once the session is up, the provider's goal against the goal the thread shows. At most one
    /// `thread.goal.updated`, live. A fresh session has no goal; a load that replayed no goal row is no evidence of anything
    /// (`GrokGoalTracker::reconcile`).
    pub fn reconcile_goal(&self, opened: GrokSessionOpened) -> Vec<RuntimeEvent> {
        let payload = self.goals.reconcile(opened);
        payload.map(|payload| self.event(RuntimeEventBody::ThreadGoalUpdated(payload), None, None)).into_iter().collect()
    }

    // --- background tasks ---

    /// The monitors a wake carries lines of, re-armed as its turn opens. A monitor's line arrives just BEFORE the wake it causes (fixture
    /// 20), so the liveness registry's turn-boundary sweep read the monitor as silent through that wake and dropped it at its end, and a
    /// code-only deploy stopped waiting for it between lines. One status-less `task.progress` per live monitor the wake names, carrying
    /// its latest line. Only the monitors the wake names: re-arming every live monitor at every wake would let unrelated wakes hold a
    /// silent one forever.
    pub fn rearm_monitors(&self, task_ids: &[String]) -> Vec<RuntimeEvent> {
        todo!()
    }

    /// Close every live background task and every live subagent. Called before `session.exited`, on the session's stop and on a
    /// session-scoped Stop, because a running state must never outlive its process (§3.1), and because a background run's own end shows
    /// only when the CLI reports it. The session closes the open calls FIRST ([`fail_open_tools`](Self::fail_open_tools)): calls before
    /// tasks, as every adapter's teardown orders them.
    ///
    /// These are the adapter's own ends, not the CLI's: a session-scoped Stop's `session/cancel` cancels a background subagent while a
    /// background shell runs on, and on past the CLI's own exit (fixture 21), so a later report that a task still runs counts it live
    /// again. The session's goal is no row of its own: the thread's goal stays as the provider last reported it, and the next session's
    /// [`reconcile_goal`](Self::reconcile_goal) compares (goals §6.3 item 4).
    pub fn stop_background_tasks(&self, notes: GrokStopNotes) -> Vec<RuntimeEvent> {
        todo!()
    }

    /// Every live tool call, failed (the parent's and every subagent's, each on its own turn and under its owner), then every open bubble
    /// and thinking block. Same rule as [`stop_background_tasks`](Self::stop_background_tasks), for the item rows, and run before it.
    pub fn fail_open_tools(&self, reason: &str) -> Vec<RuntimeEvent> {
        todo!()
    }

    /// The calls a `session/cancel` cut: every open PARENT call, failed with the reason and remembered as the adapter's end. After the
    /// cancel the CLI answers none of them (fixtures 05, 23 and 31), so left open each read in progress for good. A background launch is
    /// no open call: its call answers at once and the WORK runs on. A subagent's own calls are not the prompt's either: a cut foreground
    /// child's close with its run when `subagent_finished` comes, a background child's outlive the turn. A cut spawn no
    /// `subagent_spawned` joined never had a child: its agent ends here, `stopped`.
    pub fn cut_turn_calls(&self, reason: &str) -> Vec<RuntimeEvent> {
        todo!()
    }

    // --- requests ---

    /// `session/request_permission` → `request.opened`. Never dismissible: it blocks the agent's JSON-RPC response until it is answered
    /// (§6.2). `options` is deliberately ABSENT: the UI then shows §4.3's canonical four buttons, and `select_permission_option_id`
    /// translates the chosen decision back into Grok's own option id; forwarding the provider's list would expose "always allow" only
    /// when Grok happened to offer it and would defeat the adapter's session-grant emulation.
    pub fn request_opened(&self, input: GrokRequestOpened) -> RuntimeEvent {
        todo!()
    }

    /// `request.resolved`.
    pub fn request_resolved(&self, input: GrokRequestResolved) -> RuntimeEvent {
        todo!()
    }

    /// `_x.ai/ask_user_question` → `user-input.requested`. The turn its rows ride is stamped once by the session so the request and its
    /// resolution agree (`GrokSession::question_turn_id`). The question carries no `id` on this CLI, so its text is the key, as it is of
    /// the answer map.
    pub fn user_input_requested(&self, input: GrokUserInputRequested) -> RuntimeEvent {
        todo!()
    }

    /// `user-input.resolved`. `withdrawn`: nobody answered the question ("Question cancelled"), as for an approval.
    pub fn user_input_resolved(&self, request_id: &str, answers: Map<String, Value>, turn: &RidingTurn, withdrawn: bool) -> RuntimeEvent {
        todo!()
    }

    // --- turns ---

    /// `turn.completed`, from whichever sources settled the turn.
    pub fn turn_completed(&self, turn_id: &str, outcome: &GrokTurnOutcome, error_message: Option<&str>) -> RuntimeEvent {
        todo!()
    }

    // --- helpers ---

    /// An event of any arm of the union with the shared envelope, on `turn_id`, else on the turn live now, if any.
    pub fn event(&self, body: RuntimeEventBody, turn_id: Option<&str>, raw: Option<&RuntimeEventRaw>) -> RuntimeEvent {
        normalizer_state::event(&self.state, body, turn_id, raw)
    }
}
