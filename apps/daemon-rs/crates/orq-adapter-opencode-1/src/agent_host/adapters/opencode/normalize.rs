//! Port of apps/daemon/src/agent-host/adapters/opencode/normalize.ts
//!
//! Agent host: the OpenCode frame normaliser (spec §4.2, §4.5 OpenCode).
//!
//! Ported from T3 Code (MIT): `apps/server/src/provider/Layers/OpenCodeAdapter.ts:2215-2660` (the child routing filter and the SSE
//! switch), as a pure function over [`OpenCodeSessionState`].
//!
//! **Pure on purpose.** One frame in, `{events, signals}` out; nothing here touches the network, a timer or a process. That is what lets
//! the replay tests fold a real captured `*.ndjson` through it, and it keeps the three completion machines (which *do* need HTTP) in
//! `session.rs` where their deadlines live.
//!
//! There are **two** demuxes, both exhaustive (§10): `demux` for the thread's own session and `demux_child` for its subagents. An unknown
//! frame is surfaced as `runtime.warning`, never swallowed by a catch-all, never ending an active turn. `server.heartbeat` and the
//! dormant `session.next.*` / `*.v2.*` members are allow-listed as "known, ignored" rather than warned about every ten seconds (fixtures
//! README observation 18).
//!
//! *differs from T3:* it keeps only a child's permission and question frames and drops the other 38 (fixture 12), which is why its
//! OpenCode roster is thin. Here a child session becomes a `task.*` row set and its own work is stamped with `agentId`, so §7.6's roster
//! shows what the provider actually reports while §7.2's re-homing keeps it out of the parent timeline.
//!
//! The caller lends the state for one call and gets everything back in the result: nothing here calls out while the state is borrowed,
//! except the two functions of [`NormalizeContext`], which must not touch it.
use indexmap::IndexSet;
use orq_adapter_codex_3::agent_host::adapters::opencode::protocol::{OpenCodePermissionRequest, OpenCodeQuestionRequest, OpenCodeRawEvent};
use orq_adapter_codex_3::agent_host::adapters::opencode::state::OpenCodeSessionState;
use orq_api_agent_chat_13::api_pkg::agent_chat::{ApprovalDecision, RuntimeEvent, RuntimeEventBase, ToolLifecycleItemType};
use serde_json::Value;
use std::rc::Rc;

// --- Signals: what the runtime must act on ---

/// A frame the normaliser decoded but cannot finish handling without doing I/O (an HTTP poll, an ancestry lookup, a permission reply).
/// The runtime in `session.rs` owns every one of these, with its own deadline. A `raw: Value` is the whole frame.
#[derive(Clone, Debug, PartialEq)]
pub enum NormalizerSignal {
    /// `session.status: busy|retry` for the active turn.
    StatusBusy,
    /// `session.status: idle` for the active turn: machine (2)/(3) decide.
    StatusIdle { raw: Value },
    /// `session.idle`, which after an abort is the ONLY idle signal (observation 6).
    SessionIdle { raw: Value },
    /// The client-minted user message came back: prompt admission is confirmed.
    UserMessageObserved { message_id: String },
    /// Full access: answer this ask `once`, never `always` (§4.3).
    AutoReplyPermission { request: OpenCodePermissionRequest, raw: Value },
    /// The turn failed on a `session.error`; requests need a recovery sweep.
    TurnFailed { message: String },
    /// A request event from a session whose ancestry is not yet known.
    AncestryProbe { session_id: String, raw: OpenCodeRawEvent },
    /// `session.compacted` landed; the thread state event has already been emitted.
    Compacted,
    /// A reply the host never started began while no turn ran (the parent woken by a background `task` call's answer) and opened turn
    /// `turn_id` (`claim_reply`); its `turn.started` has already been emitted.
    TurnWoken { turn_id: String },
    /// A request reached the thread while an interrupt was ending its runs, or after one before any run has said `busy`
    /// (`holds_requests`): nothing was shown or answered, and nothing will be until the server says whether its asker still waits
    /// (`judgeHeldRequest` in `session.rs`).
    RequestAfterInterrupt { held: OpenCodeHeldRequest, raw: Value },
    /// A child whose run the adapter ended itself reports that the run goes on (`report_child_run`): the server says whether it still
    /// runs, and check `check_id` settles it (`judgeChildSurvival` in `session.rs`).
    ChildReportsRun { child_id: String, check_id: i64 },
}

rt::string_enum! {
    /// Which kind of request an [`OpenCodeHeldRequest`] is.
    pub enum OpenCodeHeldRequestType { Permission = "permission", Question = "question" }
}

/// A request held for the server's word on its asker.
#[derive(Clone, Debug, PartialEq)]
pub enum OpenCodeHeldRequest {
    /// `card_only`: full access already tried to answer it and the server refused (`autoReplyOnce` in `session.rs`), so if it is shown it
    /// is the card, never another `once`.
    Permission { request: OpenCodePermissionRequest, card_only: bool },
    Question { request: OpenCodeQuestionRequest },
}

impl OpenCodeHeldRequest {
    /// `held.type`.
    pub fn r#type(&self) -> OpenCodeHeldRequestType {
        match self {
            Self::Permission { .. } => OpenCodeHeldRequestType::Permission,
            Self::Question { .. } => OpenCodeHeldRequestType::Question,
        }
    }
    /// `held.request.id`.
    pub fn request_id(&self) -> &str {
        match self {
            Self::Permission { request, .. } => &request.id,
            Self::Question { request } => &request.id,
        }
    }
    /// `held.request.sessionID`.
    pub fn session_id(&self) -> &str {
        match self {
            Self::Permission { request, .. } => &request.session_id,
            Self::Question { request } => &request.session_id,
        }
    }
}

/// What a frame, or a request shown late, came to: the rows to emit, then what to act on, each in order.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct NormalizeResult {
    pub events: Vec<RuntimeEvent>,
    pub signals: Vec<NormalizerSignal>,
}

/// The ids and the clock of what is emitted. They must not touch the session state.
#[derive(Clone)]
pub struct NormalizeContext {
    pub event_id: Rc<dyn Fn() -> String>,
    pub now_iso: Rc<dyn Fn() -> String>,
}

// --- Small mappers ---

/// The row a tool call becomes, by the tool's name. *T3: `OpenCodeAdapter.ts:506-539`.*
pub fn to_tool_lifecycle_item_type(tool_name: &str) -> ToolLifecycleItemType {
    todo!()
}

// --- The normaliser ---

/// What [`NormalizerEmitter::base`] stamps an event with. Whatever is left out is absent on the event.
#[derive(Clone, Debug, Default)]
pub struct NormalizerEventBase<'a> {
    pub turn_id: Option<&'a str>,
    pub item_id: Option<&'a str>,
    pub request_id: Option<&'a str>,
    /// The owning subagent. Set on EVERY event decoded from a child session, so §7.2's re-homing rule keeps the child's own work out of
    /// the parent timeline and in the roster's drill-in instead.
    pub agent_id: Option<&'a str>,
    /// The context's clock by default.
    pub created_at: Option<String>,
    /// The frame the event was decoded from.
    pub raw: Option<&'a Value>,
}

/// Collects one call's events and signals. Public so `session.rs` can close requests without re-entering the demux
/// ([`emit_terminal_permission`], [`emit_terminal_question`]).
///
/// It names the thread and the session as they were when it was made, so it borrows no state: make one per call, never across a fork.
pub struct NormalizerEmitter {
    pub events: Vec<RuntimeEvent>,
    pub signals: Vec<NormalizerSignal>,
    thread_id: String,
    open_code_session_id: String,
    ctx: NormalizeContext,
}

impl NormalizerEmitter {
    /// `new NormalizerEmitter(state, ctx)`.
    pub fn new(state: &OpenCodeSessionState, ctx: &NormalizeContext) -> Self {
        Self {
            events: vec![],
            signals: vec![],
            thread_id: state.thread_id.clone(),
            open_code_session_id: state.open_code_session_id.clone(),
            ctx: ctx.clone(),
        }
    }

    /// The event clock, for a time an event states relative to now.
    pub fn now_iso(&self) -> String {
        (self.ctx.now_iso)()
    }

    /// A new event's envelope.
    pub fn base(&self, input: NormalizerEventBase<'_>) -> RuntimeEventBase {
        todo!()
    }

    /// Add an event.
    pub fn push(&mut self, event: RuntimeEvent) {
        self.events.push(event);
    }

    /// Add a signal.
    pub fn signal(&mut self, signal: NormalizerSignal) {
        self.signals.push(signal);
    }

    /// `{ events, signals }`.
    pub fn into_result(self) -> NormalizeResult {
        NormalizeResult { events: self.events, signals: self.signals }
    }
}

/// Fold one frame off `GET /event` into runtime events plus the signals the runtime must act on. Mutates `state`.
pub fn normalize_open_code_event(state: &mut OpenCodeSessionState, raw: &OpenCodeRawEvent, ctx: &NormalizeContext) -> NormalizeResult {
    todo!()
}

/// An interrupt has just ended (`asInterrupt` in `session.rs`): a new run whose `busy` the stream delivered while it was under way, after
/// the stopped run's idle, ends the interruption now, since its reply may come next.
pub fn end_interruption_if_new_run(state: &mut OpenCodeSessionState) {
    todo!()
}

// --- Subagents ---

/// Which children [`close_live_child_agents`] closes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CloseChildAgentsScope {
    #[default]
    All,
    /// A turn that FAILED on its own: only the runs that fail with it.
    Foreground,
}

/// §3.1: "a dead child never leaves a running turn": closes every live task with `task.completed {status: "stopped"}`, which the roster
/// folds to `interrupted` (§7.6). Called by `session.rs` before `session.exited`, and when a turn is interrupted or fails.
///
/// `Foreground` is a turn that FAILED on its own (a `session.error`, a rate limit): only the runs that fail with it close. A run in the
/// background outlives it (`outlives_failed_turn`): 1.18.32 cancels a background job only through `SessionRunState.cancel` (the abort a
/// Stop, a session stop or a failed admission sends), never because the turn that launched it failed. Closed, it read "interrupted"
/// while it worked, left the liveness a deploy's drain waits on, and its answer, when the job settled, found no run to be the result of.
/// It ends as any background run does: its own idle and answer, a Stop, the session's stop or the exit.
pub fn close_live_child_agents(
    state: &mut OpenCodeSessionState,
    ctx: &NormalizeContext,
    reason: Option<&str>,
    scope: CloseChildAgentsScope,
) -> Vec<RuntimeEvent> {
    todo!()
}

/// What a rewind's closing rows say: the work ended with the branch it ran on.
pub const REWIND_LEFT_BEHIND_REASON: &str = "Stopped by a rewind.";

/// A rewind forks the session and leaves its children behind (`rollbackThread` in `session.rs`): their work belongs to the abandoned
/// branch, and once the thread is on the fork their frames, their ends included, are a foreign session's, which this adapter drops. Left
/// alone, a child still working stayed running in the roster, kept the liveness registry `working`, holding every code-only deploy's
/// drain until the session exited, and no later Stop could close it. So every call a child still has open is closed `failed`, then every
/// live run `stopped` ([`close_live_child_agents`]), each saying why: calls before tasks, as every teardown.
///
/// The runs' rows ride no turn (none runs at a rewind: the host refuses one mid-turn), so no revert drops them, however the host's
/// `thread.reverted` and these rows land against each other, and a relaunch's start rides no turn either. A call's closing row rides the
/// newest turn its rows rode that the rewind keeps (`dropped_turn_ids` names the ones it removes; a turnless row is kept): the timeline
/// keys a call's row by its turn. A call whose rows all ride removed turns gets none: the revert drops those rows whichever lands first,
/// and its closer could only survive as a lone failed row. (Without the host's list, from a caller that predates it, `dropped_turn_ids`
/// is empty and every call closes on its newest.)
pub fn close_child_work_left_behind(
    state: &mut OpenCodeSessionState,
    ctx: &NormalizeContext,
    reason: &str,
    dropped_turn_ids: &IndexSet<String>,
) -> Vec<RuntimeEvent> {
    todo!()
}

/// The server's word on a child whose run the adapter ended (`report_child_run`). Running (confirmed, unlike a Grok report: the Grok
/// adapter keeps its own end on a revival), the child is RELAUNCHED under the relaunch contract: a new `task.started` naming a NEW launch
/// id, `opencode-revive:<callID>:<n>` (`launch_id`), before any row of the reopened run. The roster reopens its row, clearing the
/// adapter's end and its summary; the liveness registry counts it again. The child is back in the adapter's live set, so a Stop or the
/// exit closes it `stopped` again. Its own idle and answer end it as they end any run, once, with its result, which, for a run the
/// provider still runs as the same job, still answers in the background if its launch did. (After a failed admission the session reads
/// `error`, which the roster takes for dead: the reopened row reads `interrupted` there until the session reads live, while liveness
/// counts it.) Not running: that report was a cancelled run's last frames.
///
/// A check the child's own idle made void writes nothing. `running` is also the answer when the server cannot say: a duplicate row costs
/// less than a deploy killing running work.
pub fn settle_child_survival(
    state: &mut OpenCodeSessionState,
    child_id: &str,
    check_id: i64,
    running: bool,
    ctx: &NormalizeContext,
) -> Vec<RuntimeEvent> {
    todo!()
}

/// Are any subagents still live? Feeds §6.4's `backgroundLiveness`.
pub fn has_live_child_agents(state: &OpenCodeSessionState) -> bool {
    state.child_agents.values().any(|agent| !agent.borrow().completed)
}

// --- Requests ---

/// Show a held request whose asker still waits: the card (with full access the `once`) it would have had, on the turn running now if one
/// does (a child's question on none, `question_turn_id`). Called by `session.rs` once the server has answered (`judgeHeldRequest`).
pub fn open_held_request(state: &mut OpenCodeSessionState, held: &OpenCodeHeldRequest, raw: &Value, ctx: &NormalizeContext) -> NormalizeResult {
    todo!()
}

/// The card for an ask full access could not answer (`autoReplyOnce` in `session.rs`): the supervised path's own, never a second `once`,
/// and, after an interrupt, held for the server's word like any request.
pub fn open_permission_card(
    state: &mut OpenCodeSessionState,
    request: &OpenCodePermissionRequest,
    raw: &Value,
    ctx: &NormalizeContext,
) -> NormalizeResult {
    todo!()
}

/// Close a permission's card, once. `withdrawn`: nobody answered the card (the session's own settle: a Stop, an interrupt, a rewind, the
/// server's death) rejected it, so ingestion writes "Request cancelled" / "Question cancelled" ([`emit_terminal_question`]).
pub fn emit_terminal_permission(
    state: &mut OpenCodeSessionState,
    request_id: &str,
    decision: Option<ApprovalDecision>,
    raw: Option<&Value>,
    out: &mut NormalizerEmitter,
    withdrawn: bool,
) {
    todo!()
}

/// Close a question's card, once: `answers` in the order of its questions, `None` for a question nobody answered.
pub fn emit_terminal_question(
    state: &mut OpenCodeSessionState,
    request_id: &str,
    answers: Option<&[Vec<String>]>,
    raw: Option<&Value>,
    out: &mut NormalizerEmitter,
    withdrawn: bool,
) {
    todo!()
}
