//! Port of apps/daemon/src/agent-host/adapters/codex/normalise.ts
//!
//! Codex adapter: `codex app-server` notification → `RuntimeEvent` (spec §4.2, §4.5 Codex "Notifications").
//!
//! Ported from T3 Code (MIT): `apps/server/src/provider/Layers/CodexAdapter.ts:1304-2223`.
//!
//! The match over [`ServerNotificationMethod`] is **exhaustive** (§4.2): a protocol release that adds a notification is a compile error here,
//! and at run time a method this build has never heard of emits `runtime.warning` rather than being dropped by a catch-all (§10). A warning
//! never ends an active turn.
//!
//! Everything in this module is pure over its own state, so `raw.ndjson` can be replayed straight back through it in a test (§9).
use super::child_routing::{CodexChildNotificationRoute, child_item_id, notification_thread_id, route_codex_child_notification};
use super::items::{ClassifiedItem, CodexThreadItem, classify_item, codex_item_id, codex_item_type, pick, present, text};
use indexmap::{IndexMap, IndexSet};
use orq_adapter_codex_3::agent_host::adapters::codex::generated::ServerNotificationMethod;
use orq_adapter_codex_3::agent_host::adapters::codex::generated::protocol::v2::{
    RateLimitSnapshot, RateLimitWindow, ThreadTokenUsage, ThreadTokenUsageUpdatedNotification, TokenUsageBreakdown,
};
use orq_adapter_codex_3::agent_host::adapters::codex::goal::{CodexGoalTracker, agent_goal_from_codex};
use orq_adapter_codex_3::agent_host::adapters::codex::usage::{CodexUsageTracker, CompleteTurnOptions, usage_windows_from_rate_limits};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    AccountRateLimitsUpdatedPayload, AuthStatusPayload, CanonicalItemType, CanonicalRequestType, ContentDeltaPayload, GoalUpdatedPayload,
    HookCompletedPayload, HookOutcome, HookStartedPayload, ItemLifecyclePayload, ModelReroutedPayload, ProviderRefs, ProviderUsageLimitsUpdate,
    RuntimeContentStreamKind, RuntimeErrorClass, RuntimeErrorPayload, RuntimeEvent, RuntimeEventBase, RuntimeEventBody, RuntimeEventRaw,
    RuntimeEventRawSource, RuntimeEventType, RuntimeFailureReason, RuntimeItemStatus, RuntimePlanStep, RuntimePlanStepStatus,
    RuntimeTaskCompletedStatus, RuntimeTaskStatus, RuntimeTaskUsage, RuntimeThreadState, RuntimeTurnState, RuntimeUserInputResponseMode, RuntimeWarningPayload, TaskAgentKind,
    TaskAgentLinkage, TaskCompletedPayload, TaskProgressPayload, TaskStartedPayload, TaskUpdatedPayload, ThreadMetadataUpdatedPayload,
    ThreadStartedPayload, ThreadStateChangedPayload, ThreadTokenUsageUpdatedPayload, ToolProgressPayload, TurnCompletedPayload,
    TurnDiffUpdatedPayload, TurnPlanUpdatedPayload, TurnProposedCompletedPayload, TurnProposedDeltaPayload, TurnStartedPayload,
    UserInputQuestion, UserInputQuestionOption, UserInputRequestedPayload,
};
use rt::date::Date;
use rt::{Error, Result, json, str16};
use serde::Serialize;
use serde_json::{Value, json};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// An event before the session stamps `eventId`, `threadId` and `createdAt`. Keeping the envelope out of this module is what makes a replay
/// test byte-stable against an injected `IdGen`.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RuntimeEventDraft {
    /// `type` and `payload`.
    #[serde(flatten)]
    pub body: RuntimeEventBody,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub turn_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub item_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider_refs: Option<ProviderRefs>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub raw: Option<RuntimeEventRaw>,
}

impl RuntimeEventDraft {
    /// A draft of this body, every optional field absent.
    pub fn new(body: RuntimeEventBody) -> Self {
        Self { body, turn_id: None, item_id: None, request_id: None, agent_id: None, provider_refs: None, raw: None }
    }

    /// The `type` literal.
    pub const fn event_type(&self) -> RuntimeEventType {
        self.body.event_type()
    }

    /// The event: this draft with its envelope.
    pub fn stamp(self, event_id: String, thread_id: String, created_at: String) -> RuntimeEvent {
        RuntimeEvent::new(
            RuntimeEventBase {
                event_id,
                thread_id,
                created_at,
                turn_id: self.turn_id,
                item_id: self.item_id,
                request_id: self.request_id,
                agent_id: self.agent_id,
                provider_refs: self.provider_refs,
                raw: self.raw,
            },
            self.body,
        )
    }
}

/// Codex's raw source for a server notification (§4.2 `RuntimeEventRawSource`).
const CODEX_RAW_NOTIFICATION: RuntimeEventRawSource = RuntimeEventRawSource::CodexAppServerNotification;
/// Codex's raw source for a server→client request.
pub const CODEX_RAW_REQUEST: RuntimeEventRawSource = RuntimeEventRawSource::CodexAppServerRequest;

/// What a [`CodexNormaliser`] is made with.
#[derive(Clone, Default)]
pub struct CodexNormaliserOptions {
    pub usage: Rc<CodexUsageTracker>,
    /// The session's own provider thread id, once `thread/start` / `thread/resume` has answered. Until then every notification is ours by
    /// construction (no child can exist yet). Notifications for any OTHER thread are routed as collab-child traffic (`child_routing.rs`).
    /// `None`: never known. Never called while the normaliser holds a borrow.
    pub own_thread_id: Option<Rc<dyn Fn() -> Option<String>>>,
    /// The thread's goal as this session knows it (goals §6). The session owns it (it seeds it from the fold, weighs the resume snapshot with
    /// it and feeds it the responses to its own goal requests) and shares it here, as it shares `usage`. `None`: a fresh one.
    pub goals: Option<Rc<CodexGoalTracker>>,
}

/// A collab child's call still in progress, under its namespaced id (`child_item_id`).
#[derive(Clone)]
struct OpenChildItem {
    child_thread_id: String,
    /// The child's OWN provider turn, the one whose `turn/completed` abandons it.
    child_turn_id: String,
    item_type: CanonicalItemType,
    /// The PARENT turn live when the call started, or `None` between parent turns: every row of the call rides it, its output chunks and its
    /// end included: one call, one turn key. A child's own turn is a turn of another provider thread, which this thread's fold, index and
    /// rewinds know nothing of.
    turn_id: Option<String>,
    provider_item_id: String,
    /// The call's row title, which names its progress heartbeats in the roster.
    title: Option<String>,
}

/// A rate-limit window as last reported.
#[derive(Clone, Copy)]
struct RememberedRateLimitWindow {
    used_percent: f64,
    /// Unix seconds.
    resets_at: Option<f64>,
}

/// The linkage of a child's launch record.
#[derive(Clone)]
struct LaunchedChild {
    agent_path: String,
    title: String,
    parent_agent_id: Option<String>,
}

/// What a collab call asked a child to do, waiting for the start it prompts.
#[derive(Clone)]
struct WaitingPrompt {
    call_id: String,
    prompt: String,
}

/// How many settled turn ids the normaliser remembers. The guard's only question is whether the turn whose `turn/start` reply is arriving
/// right now has already completed, so a handful would do; 64 leaves room for a provider that batches replies.
const SETTLED_TURNS_CAP: usize = 64;

/// The collab tools whose `prompt` starts a child's run: a spawn, and input to an idle child (`followup_task` "trigger[s] a turn if it is
/// idle"). A `sendMessage` "does not trigger a new turn", and a `wait`, `close`, `resume` or `list` asks the child nothing (fixtures README
/// observations 19 and 21).
const RUN_PROMPTING_COLLAB_TOOLS: &[&str] = &["spawnAgent", "sendInput", "followupTask"];

/// How many spawn prompts, and spent calls, the normaliser remembers: a start takes its prompt within a few frames of the call, and a late
/// frame of a spent call follows it closely, so this only stops the maps growing with the session.
const COLLAB_PROMPT_MEMORY: usize = 256;

/// Per-session normalisation state, shared as an `Rc`. Every method takes `&self`; no event it returns was emitted yet: the caller emits
/// them, in order. It calls out only to `own_thread_id`.
pub struct CodexNormaliser {
    usage: Rc<CodexUsageTracker>,
    own_thread_id: Option<Rc<dyn Fn() -> Option<String>>>,
    goals: Rc<CodexGoalTracker>,
    /// `turn/diff/updated` is cumulative and repeats; de-duplicate on content.
    last_diff: RefCell<Option<String>>,
    /// itemId → canonical item type, while the item is still `inProgress`.
    open_items: RefCell<IndexMap<String, CanonicalItemType>>,
    /// itemId → the turn it belongs to, so a settle closes only that turn's items.
    open_item_turns: RefCell<IndexMap<String, String>>,
    /// A collab child's calls still in progress, by namespaced id. Kept apart from `open_items`: a child works on past the parent's turn
    /// (§3.1), so the parent's `turn/completed` must not close them; the child's own does, or its `thread/closed`, or a Stop or the exit
    /// ([`close_open_items`](Self::close_open_items)).
    open_child_items: RefCell<IndexMap<String, OpenChildItem>>,
    /// Set while a turn is live, so `turn.completed` can carry the usage.
    active_turn_id: RefCell<Option<String>>,
    turn_model: RefCell<Option<String>>,
    turn_effort: RefCell<Option<String>>,
    /// The last error notification of the active turn, for its `errorMessage`.
    last_turn_error: RefCell<Option<String>>,
    /// The `codexErrorInfo` of the active turn's last error notification, retry or terminal: a failed completion that names no status of its
    /// own is classed by it (a 429 retry run can end in a bare completion).
    last_turn_error_info: RefCell<Option<Value>>,
    /// The active turn already raised its usage-limit `runtime.error`.
    turn_limit_raised: Cell<bool>,
    /// The account's rate-limit windows as `account/rateLimits/updated` last reported them, keyed `<limitId>:<primary|secondary>`, so a
    /// terminal usage-limit error can say when the exhausted window resets (workflows §5.4). Sparse updates merge: a `null` window is "not
    /// reported", never "cleared".
    rate_limit_windows: RefCell<IndexMap<String, RememberedRateLimitWindow>>,
    /// Agent paths seen, so the `/root` trap never registers the root as a child.
    known_agent_paths: RefCell<IndexSet<String>>,
    /// Child thread id → its live turn id, so Stop can reach the fleet (§4.5).
    child_turns: RefCell<IndexMap<String, String>>,
    /// Child thread id → the linkage of the launch record this session saw (`subAgentActivity started`), repeated on the start of every later
    /// run. A child missing here was launched before this session: a resume after a host restart.
    launched_children: RefCell<IndexMap<String, LaunchedChild>>,
    /// Child thread id → the calls it has finished, the roster's `toolUses`.
    child_tool_uses: RefCell<IndexMap<String, i64>>,
    /// Child thread id → its current run's last finished message: the run's answer, which its end record carries as the agent's result. Taken
    /// by that end, and dropped when the child's next turn starts.
    child_answers: RefCell<IndexMap<String, String>>,
    /// Children whose current run's end record (`subAgentActivity` `completed`/`interrupted`) was written. Codex sends the record just before
    /// the child's own `turn/completed`, which then says nothing more: its `idle` would demote the ended row until the record's second copy
    /// restored it. Cleared when the child's next turn starts.
    end_recorded: RefCell<IndexSet<String>>,
    /// Launch and end records already written, by record id. Codex sends every `subAgentActivity` twice, as `item/started` and
    /// `item/completed` of the same record, 1–3 ms apart (fixtures README observation 24). Bounded.
    seen_agent_records: RefCell<IndexSet<String>>,
    /// Children with a settled run behind them (their own `turn/completed` or `thread/closed`, a `subAgentActivity`
    /// `completed`/`interrupted`, or a Stop that closed them), so the next turn one starts is a NEW run.
    settled_children: RefCell<IndexSet<String>>,
    /// Children whose turn in progress a relaunch opened. A `subAgentActivity` `completed`/`interrupted` arriving during it is about the run
    /// before (the records' order against the child's own notifications is unverified) and writing its end would settle the new run, so it
    /// only marks the child settled; the run ends at its own `turn/completed`.
    relaunched_turns: RefCell<IndexSet<String>>,
    /// What a collab call asked a child to do, waiting for the start of the run it prompts, the top of the agent's drill-in (§7.6): by the
    /// child the call addresses (`receiverThreadIds`). A prompt reaches a start only when its call is read first (fixtures README observation
    /// 21). A call is keyed as its item is: the parent's by its own id, a child's by its namespaced one.
    child_prompts: RefCell<IndexMap<String, WaitingPrompt>>,
    /// A spawn's prompt, by its own call id: the id a launch record carries before any receiver is named.
    spawn_prompts: RefCell<IndexMap<String, String>>,
    /// Calls whose prompt is spent: a run took it; the call ended `failed` or `interrupted`; a turn's end closed it with no end of its own; or
    /// a Stop with no turn running, or the exit, abandoned it while it waited. A later frame of one records nothing. Collab calls only.
    spent_calls: RefCell<IndexSet<String>>,
    /// Turns already settled by `turn/completed`. `turn/start`'s response can arrive AFTER the completion notification for the same turn, and
    /// re-activating it would leave the session `running` forever (Q1 finding 3). Bounded to the most recent [`SETTLED_TURNS_CAP`]: insertion
    /// order is eviction order. The child bookkeeping above needs no cap: it grows by one entry per child thread a session sees, not per
    /// turn.
    settled_turns: RefCell<IndexSet<String>>,
    /// The name the session registered our `orquester` server under, once it knows it.
    session_tools_server_name: RefCell<Option<String>>,
}

impl CodexNormaliser {
    /// `new CodexNormaliser(options)`.
    pub fn new(options: CodexNormaliserOptions) -> Self {
        Self {
            usage: options.usage,
            own_thread_id: options.own_thread_id,
            goals: options.goals.unwrap_or_else(|| Rc::new(CodexGoalTracker::new(Default::default()))),
            last_diff: RefCell::default(),
            open_items: RefCell::default(),
            open_item_turns: RefCell::default(),
            open_child_items: RefCell::default(),
            active_turn_id: RefCell::default(),
            turn_model: RefCell::default(),
            turn_effort: RefCell::default(),
            last_turn_error: RefCell::default(),
            last_turn_error_info: RefCell::default(),
            turn_limit_raised: Cell::default(),
            rate_limit_windows: RefCell::default(),
            known_agent_paths: RefCell::default(),
            child_turns: RefCell::default(),
            launched_children: RefCell::default(),
            child_tool_uses: RefCell::default(),
            child_answers: RefCell::default(),
            end_recorded: RefCell::default(),
            seen_agent_records: RefCell::default(),
            settled_children: RefCell::default(),
            relaunched_turns: RefCell::default(),
            child_prompts: RefCell::default(),
            spawn_prompts: RefCell::default(),
            spent_calls: RefCell::default(),
            settled_turns: RefCell::default(),
            session_tools_server_name: RefCell::default(),
        }
    }

    /// The name the session registered our `orquester` server under; `None` until it knows it.
    pub fn session_tools_server_name(&self) -> Option<String> {
        self.session_tools_server_name.borrow().clone()
    }

    /// Set [`session_tools_server_name`](Self::session_tools_server_name): `Some("")` says this session registered none.
    pub fn set_session_tools_server_name(&self, name: Option<String>) {
        *self.session_tools_server_name.borrow_mut() = name;
    }

    /// True when `turn/completed` has already settled this turn (Q1 finding 3).
    pub fn has_settled(&self, turn_id: &str) -> bool {
        self.settled_turns.borrow().contains(turn_id)
    }

    /// Live collab children as `(child_thread_id, child_turn_id)` (§4.5 step 3).
    pub fn live_child_turns(&self) -> Vec<(String, String)> {
        self.child_turns.borrow().iter().map(|(child, turn)| (child.clone(), turn.clone())).collect()
    }

    /// Called by the session when it starts a turn, before any notification.
    pub fn note_turn_started(&self, turn_id: &str, model: Option<&str>, effort: Option<&str>) {
        *self.active_turn_id.borrow_mut() = Some(turn_id.to_owned());
        *self.turn_model.borrow_mut() = model.map(str::to_owned);
        *self.turn_effort.borrow_mut() = effort.map(str::to_owned);
        self.forget_turn_error();
        self.usage.begin_turn(turn_id);
    }

    /// The thread's settings moved without a turn (`thread/settings/update`, goals §4.6): the turns Codex starts next, a goal's, run on them,
    /// so their `turn.started` names them. An effort left out is left as it was, as the provider leaves it.
    pub fn note_thread_settings(&self, model: &str, effort: Option<&str>) {
        *self.turn_model.borrow_mut() = Some(model.to_owned());
        if let Some(effort) = effort {
            *self.turn_effort.borrow_mut() = Some(effort.to_owned());
        }
    }

    /// Called when the session settles a turn outside the protocol (child death).
    pub fn note_turn_settled(&self) {
        self.active_turn_id.take();
        self.forget_turn_error();
    }

    fn forget_turn_error(&self) {
        self.last_turn_error.take();
        self.last_turn_error_info.take();
        self.turn_limit_raised.set(false);
    }

    /// Forget the agent bookkeeping a dead child abandoned (Q1 finding 19).
    ///
    /// The known agent paths are otherwise pruned only by a terminal `subAgentActivity`, which an interrupted fleet never sends, so
    /// `hasSubagents` would stay true for the session's life, and the child turns would keep naming turns nothing can interrupt any more.
    ///
    /// Both callers, a Stop and the session's exit, close every live task `stopped` beside it, so every child this session knows has a
    /// settled run behind it, whether or not an end of its own ever follows: the next turn one starts is a new run.
    ///
    /// The prompts collab calls left waiting go too, and their calls are spent: the child's next run may be one no call prompted, and after
    /// this teardown nothing tells a delivered prompt from an abandoned one, so neither what a call left nor its own end arriving later is
    /// that run's prompt: an absence, the safe side. Only this teardown's callers reach it: a Stop with no turn running, a dead transport, the
    /// exit. The Stop of a RUNNING turn does not; its turn's end closes the calls it abandons instead
    /// ([`close_open_items`](Self::close_open_items)).
    pub fn forget_agents(&self) {
        self.settled_children.borrow_mut().extend(self.launched_children.borrow().keys().cloned());
        self.settled_children.borrow_mut().extend(self.child_turns.borrow().keys().cloned());
        self.known_agent_paths.borrow_mut().clear();
        self.child_turns.borrow_mut().clear();
        self.relaunched_turns.borrow_mut().clear();
        for call_id in self.spawn_prompts.take().into_keys() {
            self.remember_spent_call(&call_id);
        }
        for waiting in self.child_prompts.take().into_values() {
            self.remember_spent_call(&waiting.call_id);
        }
    }

    /// Forget the agents a SETTLED turn started, once its usage has been read (Q1 finding 19, W1's report).
    ///
    /// The known agent paths answer one question, "did *this* turn have subagents?", and are otherwise pruned only by a terminal
    /// `subAgentActivity`. Left alone they make `hasSubagents` true for every later turn in the session; cleared at interrupt time instead,
    /// they report `false` for the very turn that HAD the subagents. So they are cleared here: after the read, at the only moment the answer
    /// is final.
    ///
    /// Deliberately NOT [`forget_agents`](Self::forget_agents): the child turns must outlive their parent turn. A collab child keeps working
    /// after `turn/completed` (§3.1), and they are the only thing §6.2's session-scoped Stop has left to reach the fleet with (R6).
    pub fn forget_turn_agents(&self) {
        self.known_agent_paths.borrow_mut().clear();
    }

    /// Item ids still `inProgress`, used to close them when a child dies, a collab child's calls included, under their namespaced ids.
    pub fn open_item_ids(&self) -> Vec<String> {
        self.open_items.borrow().keys().chain(self.open_child_items.borrow().keys()).cloned().collect()
    }

    /// Close every item still `inProgress` and forget it (R3 finding 1, Q1 19). `status` is `Completed` or `Failed`.
    ///
    /// `turn/interrupt` **silently abandons** in-progress items: no `item/completed` ever arrives for them (fixtures README obs. 5), and a
    /// SIGTERM'd child stops mid-item too (obs. 16). Without this the timeline keeps a permanently spinning command row after every Stop, and
    /// the open items grow for the session's life, pinning the liveness window at the 30-minute active-tool one.
    ///
    /// `turn_id` scopes the close-out so a settled turn does not reap a later turn's items; `None` closes everything (the child is gone, or a
    /// Stop ended the background work), a collab child's calls too, which a parent's settling turn never closes: the child's own turn ends
    /// them.
    ///
    /// A collab call closed here had no end of its own, so whether it delivered its prompt is unknown: what it left waiting is dropped. This is
    /// how the Stop of a RUNNING turn keeps a call it cut from prompting the child's next run.
    pub fn close_open_items(&self, status: RuntimeItemStatus, turn_id: Option<&str>, raw: Option<&RuntimeEventRaw>) -> Vec<RuntimeEventDraft> {
        let open: Vec<(String, CanonicalItemType)> = self.open_items.borrow().iter().map(|(id, item_type)| (id.clone(), *item_type)).collect();
        let mut events = Vec::new();
        for (item_id, item_type) in open {
            let item_turn = self.open_item_turns.borrow().get(&item_id).cloned();
            if turn_id.is_some() && item_turn.is_some() && item_turn.as_deref() != turn_id {
                continue;
            }
            if item_type == CanonicalItemType::CollabAgentToolCall {
                self.abandon_call(&item_id);
            }
            events.push(self.close_open_item(&item_id, item_type, status, raw));
        }
        if turn_id.is_none() {
            events.extend(self.close_child_items(status, |_| true, raw));
        }
        events
    }

    /// Translate one server notification: its method as it came (one this build does not know included) and its `params` (`null` when the
    /// frame has none).
    ///
    /// Empty for a notification that is deliberately not represented in the §4.2 union; those are listed explicitly in the match, never
    /// reached by a default arm. Fails where TS would throw on a malformed frame, which the peer reports as an unknown one.
    pub fn notification(&self, method: &str, params: &Value) -> Result<Vec<RuntimeEventDraft>> {
        // Collab children are separate threads on the SAME connection, so the first question about any notification is whose thread it is about
        // (§4.5 "Trap"; R3 finding 2). No thread id means the notification is connection-scoped (`account/rateLimits/updated`) and is ours.
        let own = self.own_thread_id.as_ref().and_then(|own| own());
        match (own, notification_thread_id(method, params)) {
            (Some(own), Some(about)) if about != own => self.child_notification(method, about, params),
            _ => self.notification_for_own_thread(method, params),
        }
    }

    /// Translate a notification that belongs to THIS thread. Reached directly by [`notification`](Self::notification), and by the child
    /// router's `Parent` route for a parent-owned or unknown method.
    fn notification_for_own_thread(&self, method: &str, params: &Value) -> Result<Vec<RuntimeEventDraft>> {
        use RuntimeEventBody as Body;
        use ServerNotificationMethod as Method;
        let raw = || raw_notification(method, params);
        // An event with its frame and nothing else on the envelope, one that names its turn, and one that names its item too.
        let plain = |body: Body| RuntimeEventDraft { raw: Some(raw()), ..RuntimeEventDraft::new(body) };
        let of_turn = |body: Body, turn_id: Option<&str>| RuntimeEventDraft {
            turn_id: turn_id.map(str::to_owned),
            provider_refs: Some(ProviderRefs { provider_turn_id: turn_id.map(str::to_owned), ..Default::default() }),
            ..plain(body)
        };
        let of_item = |body: Body| {
            let (turn_id, item_id) = (text(params, "turnId"), text(params, "itemId"));
            RuntimeEventDraft { item_id: item_id.map(str::to_owned), provider_refs: Some(item_refs(turn_id, item_id)), ..of_turn(body, turn_id) }
        };
        let thread_state = |state: RuntimeThreadState| plain(Body::ThreadStateChanged(ThreadStateChangedPayload::new(state)));
        let warning = |message: String, detail: Option<Value>| {
            plain(Body::RuntimeWarning(RuntimeWarningPayload { message, detail, ..Default::default() }))
        };
        let content = |stream_kind: RuntimeContentStreamKind| {
            of_item(Body::ContentDelta(ContentDeltaPayload::new(stream_kind, text(params, "delta").unwrap_or_default())))
        };

        let event = match Method::from(method) {
            // Thread.
            Method::ThreadStarted => plain(Body::ThreadStarted(ThreadStartedPayload {
                provider_thread_id: string(member(params, "thread", "id")?, "id"),
            })),
            // `activeFlags: ["waitingOnApproval"]` IS emitted on this CLI, contrary to §4.2's "waiting is never emitted". `waiting` has no arm
            // in `RuntimeThreadState`, so the flag is carried as state `active`: the host still derives "waiting on you" from the open request.
            Method::ThreadStatusChanged => thread_state(thread_state_of(member(params, "status", "type")?)),
            Method::ThreadArchived => thread_state(RuntimeThreadState::Archived),
            Method::ThreadClosed | Method::ThreadDeleted => thread_state(RuntimeThreadState::Closed),
            Method::ThreadUnarchived => thread_state(RuntimeThreadState::Active),
            Method::ThreadNameUpdated => {
                plain(Body::ThreadMetadataUpdated(ThreadMetadataUpdatedPayload { name: text(params, "threadName").map(str::to_owned) }))
            }
            Method::ThreadTokenUsageUpdated => {
                let usage = self.usage.observe(&token_usage_notification(params)?);
                RuntimeEventDraft {
                    turn_id: non_empty_text(params, "turnId"),
                    ..plain(Body::ThreadTokenUsageUpdated(ThreadTokenUsageUpdatedPayload { usage }))
                }
            }
            // Never observed on 0.154.0: the signal is the `contextCompaction` ITEM (fixtures README observation 8). Handled anyway so an older
            // or newer server that does emit it is not a warning.
            Method::ThreadCompacted => plain(Body::ThreadStateChanged(self.compacted())),

            // Turn.
            Method::TurnStarted => {
                let turn_id = string(member(params, "turn", "id")?, "id");
                *self.active_turn_id.borrow_mut() = Some(turn_id.clone());
                self.usage.begin_turn(&turn_id);
                of_turn(
                    Body::TurnStarted(TurnStartedPayload { model: self.turn_model.borrow().clone(), effort: self.turn_effort.borrow().clone() }),
                    Some(&turn_id),
                )
            }
            Method::TurnCompleted => {
                let turn = member(params, "turn", "status")?;
                let turn_id = string(turn, "id");
                let state = turn_state(text(turn, "status"));
                let interrupted = matches!(state, RuntimeTurnState::Interrupted | RuntimeTurnState::Cancelled);
                // NOTE: `turn.items` is `[]` with `itemsView:"notLoaded"` on an interrupted turn: a fold that trusts it erases the turn (fixtures
                // README observation 3). Nothing here reads it.
                let has_subagents = !self.known_agent_paths.borrow().is_empty();
                let token_usage = self.usage.complete_turn(&turn_id, CompleteTurnOptions { interrupted, has_subagents });
                // AFTER the read, never before: the answer belongs to the turn that is settling, and the next turn must start from an empty set.
                self.forget_turn_agents();
                let error_message = present(turn, "error")
                    .and_then(|error| text(error, "message"))
                    .map(str::to_owned)
                    .or_else(|| self.last_turn_error.borrow().clone());
                let limit = if state == RuntimeTurnState::Failed { self.completion_limit(turn, error_message.as_deref(), &raw) } else { None };
                if self.active_turn_id.borrow().as_deref() == Some(turn_id.as_str()) {
                    self.active_turn_id.take();
                }
                self.forget_turn_error();
                self.remember_settled_turn(&turn_id);
                // A turn the provider abandoned leaves its in-progress items with no `item/completed` of their own (R3 finding 1). Close them
                // BEFORE the turn row so the timeline never shows a tool still running under a finished turn.
                let close_as = if interrupted { RuntimeItemStatus::Failed } else { RuntimeItemStatus::Completed };
                let mut events = self.close_open_items(close_as, Some(&turn_id), Some(&raw()));
                events.extend(limit);
                events.push(of_turn(
                    Body::TurnCompleted(TurnCompletedPayload {
                        token_usage: Some(token_usage),
                        error_message: error_message.as_deref().map(presentable_error),
                        ..TurnCompletedPayload::new(state)
                    }),
                    Some(&turn_id),
                ));
                return Ok(events);
            }
            Method::TurnDiffUpdated => {
                // Cumulative and repeated: five notifications for two distinct diffs in `11-…`. De-duplicate on CONTENT, not on arrival.
                let diff = string(params, "diff");
                if self.last_diff.borrow().as_ref() == Some(&diff) {
                    return Ok(Vec::new());
                }
                *self.last_diff.borrow_mut() = Some(diff.clone());
                of_turn(Body::TurnDiffUpdated(TurnDiffUpdatedPayload { unified_diff: diff }), text(params, "turnId"))
            }
            Method::TurnPlanUpdated => {
                let plan = member(params, "plan", "map")?.as_array().map_or(&[][..], Vec::as_slice);
                of_turn(
                    Body::TurnPlanUpdated(TurnPlanUpdatedPayload {
                        explanation: params.get("explanation").map(|explanation| explanation.as_str().map(str::to_owned)),
                        plan: plan
                            .iter()
                            .map(|step| RuntimePlanStep {
                                step: string(step, "step"),
                                status: text(step, "status").and_then(RuntimePlanStepStatus::from_name).unwrap_or(RuntimePlanStepStatus::Pending),
                            })
                            .collect(),
                    }),
                    text(params, "turnId"),
                )
            }

            // Items.
            Method::ItemStarted => return self.item_lifecycle(Phase::Started, params, &raw()),
            Method::ItemCompleted => return self.item_lifecycle(Phase::Completed, params, &raw()),
            Method::ItemFileChangePatchUpdated => of_item(Body::ItemUpdated(ItemLifecyclePayload {
                status: Some(RuntimeItemStatus::InProgress),
                data: Some(params.clone()),
                ..ItemLifecyclePayload::new(CanonicalItemType::FileChange)
            })),
            Method::ItemMcpToolCallProgress => of_item(Body::ToolProgress(ToolProgressPayload {
                tool_use_id: string(params, "itemId"),
                summary: non_empty_text(params, "message"),
                ..Default::default()
            })),

            // Content.
            Method::ItemAgentMessageDelta => content(RuntimeContentStreamKind::AssistantText),
            Method::ItemReasoningTextDelta => content(RuntimeContentStreamKind::ReasoningText),
            Method::ItemReasoningSummaryTextDelta => content(RuntimeContentStreamKind::ReasoningSummaryText),
            // Never fired in the captures: short commands deliver their whole output in `item/completed.aggregatedOutput` instead, which is why
            // `content.delta {command_output}` cannot be the only path to command output (fixtures README observation 18).
            Method::ItemCommandExecutionOutputDelta => content(RuntimeContentStreamKind::CommandOutput),
            Method::ItemFileChangeOutputDelta => content(RuntimeContentStreamKind::FileChangeOutput),
            Method::ItemPlanDelta => of_item(Body::TurnProposedDelta(TurnProposedDeltaPayload { delta: string(params, "delta") })),

            // Hooks. §4.2 marks the hook group "Claude only", but it is a Codex notification too, and on an Orquester host it is ALWAYS present
            // because the daemon installs its own agent hooks (fixtures README observation 18).
            Method::HookStarted => {
                let run = member(params, "run", "id")?;
                RuntimeEventDraft {
                    turn_id: text(params, "turnId").map(str::to_owned),
                    ..plain(Body::HookStarted(HookStartedPayload {
                        hook_id: string(run, "id"),
                        hook_name: hook_name(run),
                        hook_event: string(run, "eventName"),
                    }))
                }
            }
            Method::HookCompleted => {
                let run = member(params, "run", "entries")?;
                RuntimeEventDraft {
                    turn_id: text(params, "turnId").map(str::to_owned),
                    ..plain(Body::HookCompleted(HookCompletedPayload {
                        stderr: hook_stderr(run),
                        ..HookCompletedPayload::new(string(run, "id"), hook_outcome(text(run, "status")))
                    }))
                }
            }

            // Warnings.
            Method::Error => {
                let error = member(params, "error", "message")?;
                let provider_message = string(error, "message");
                let message = presentable_error(&provider_message);
                let info = present(error, "codexErrorInfo");
                *self.last_turn_error.borrow_mut() = Some(provider_message);
                *self.last_turn_error_info.borrow_mut() = info.cloned();
                let detail = Some(Value::Object(pick(error, &["codexErrorInfo"])));
                let turn_id = non_empty_text(params, "turnId");
                // `willRetry` maps DIRECTLY onto §10's "retryable provider errors are runtime.warning, terminal ones runtime.error": no
                // heuristic needed (fixtures README observation 13).
                if json::truthy_opt(params.get("willRetry")) {
                    RuntimeEventDraft { turn_id, ..warning(message, detail) }
                } else {
                    // Only the TERMINAL error names an account failure (workflows §5.4): a retry that may still succeed is not acted on.
                    let reason = failure_reason_of(info);
                    let usage_limit = reason == Some(RuntimeFailureReason::UsageLimit);
                    let resets_at = if usage_limit { self.exhausted_window_resets_at() } else { None };
                    if usage_limit {
                        self.turn_limit_raised.set(true);
                    }
                    RuntimeEventDraft {
                        turn_id,
                        ..plain(Body::RuntimeError(RuntimeErrorPayload {
                            detail,
                            reason,
                            resets_at,
                            ..RuntimeErrorPayload::new(message, error_class_of(info))
                        }))
                    }
                }
            }
            Method::Warning | Method::GuardianWarning => warning(string(params, "message"), None),
            // §4.2 deliberately has no `config.warning` arm; surfacing it as a runtime warning is what keeps §10's "never dropped by a
            // catch-all". It arrives BEFORE the first request, so the session must already be listening (fixtures README observation 18).
            Method::ConfigWarning | Method::DeprecationNotice => warning(string(params, "summary"), present(params, "details").cloned()),
            Method::WindowsWorldWritableWarning => warning(json::stringify(params), None),

            // Account.
            Method::AccountRateLimitsUpdated => {
                let snapshot = rate_limit_snapshot(member(params, "rateLimits", "limitId")?);
                self.remember_rate_limit_windows(&snapshot);
                let windows = usage_windows_from_rate_limits(&snapshot)?;
                plain(Body::AccountRateLimitsUpdated(AccountRateLimitsUpdatedPayload { limits: ProviderUsageLimitsUpdate { windows } }))
            }
            Method::AccountLoginCompleted => plain(Body::AuthStatus(AuthStatusPayload {
                is_authenticating: Some(false),
                error: text(params, "error").map(str::to_owned),
                ..Default::default()
            })),
            Method::ModelProviderAuthRecoveryStarted => {
                plain(Body::AuthStatus(AuthStatusPayload { is_authenticating: Some(true), ..Default::default() }))
            }
            Method::ModelProviderAuthRecoveryCompleted => {
                plain(Body::AuthStatus(AuthStatusPayload { is_authenticating: Some(false), ..Default::default() }))
            }

            // Model.
            Method::ModelRerouted => of_turn(
                Body::ModelRerouted(ModelReroutedPayload {
                    from_model: string(params, "fromModel"),
                    to_model: string(params, "toModel"),
                    reason: string(params, "reason"),
                }),
                text(params, "turnId"),
            ),

            // The provider's own goal (goals §6.2.1): after every set, on the model's `create_goal` / `update_goal`, on progress flushes and at
            // turn stop, and once as a snapshot after every `thread/resume`, which is the `cleared` fixture 07 records. The tracker names the
            // change and decides whether it is news; a collab child's goal never reaches here, it is child chatter (`child_routing.rs`).
            Method::ThreadGoalUpdated => {
                let provider_goal = params.get("goal");
                let Some(goal) = provider_goal.and_then(agent_goal_from_codex) else {
                    // A status this build does not know: surfaced, never folded as a clear and never dropped (§10). The tracked goal stays as it
                    // was, but the provider did speak: counted, and a snapshot it was is over.
                    self.goals.unreadable();
                    return Ok(vec![warning("Unrecognised codex goal".to_owned(), provider_goal.cloned())]);
                };
                let options = GoalUpdatedEventsOptions { turn_id: text(params, "turnId").map(str::to_owned), raw: Some(raw()) };
                return Ok(goal_updated_events(self.goals.notified(Some(goal)), options));
            }
            Method::ThreadGoalCleared => {
                return Ok(goal_updated_events(self.goals.notified(None), GoalUpdatedEventsOptions { turn_id: None, raw: Some(raw()) }));
            }

            // Handled, no arm. Every method below is KNOWN and deliberately produces no runtime event. Listing them one by one rather than
            // letting a default arm swallow them is the whole point of §10: adding a notification to the protocol breaks this match instead of
            // silently disappearing.
            Method::ThreadSettingsUpdated // sticky thread config; read by the session, not the timeline
            | Method::ThreadReverted // §5.5 revert is host-orchestrated; the ack adds nothing
            | Method::ThreadQueueChanged
            | Method::ThreadProjectUpdated
            | Method::ThreadEnvironmentConnected
            | Method::ThreadEnvironmentDisconnected
            | Method::ProjectChanged
            | Method::SkillsChanged // a probe-refresh signal, not a timeline row
            | Method::FsChanged
            | Method::ServerRequestResolved // our answer's ack, or a card the server resolved itself; the session writes the row
            | Method::ItemReasoningSummaryPartAdded
            | Method::ItemCommandExecutionTerminalInteraction
            | Method::ItemAutoApprovalReviewStarted
            | Method::ItemAutoApprovalReviewCompleted
            | Method::AutoApprovalReviewStrictReviewRequired
            | Method::RawResponseItemCompleted
            | Method::RawResponseCompleted
            | Method::CommandExecOutputDelta // the standalone exec API, not a thread item
            | Method::ProcessOutputDelta
            | Method::ProcessExited
            | Method::McpServerStartupStatusUpdated // 190 across the captures; pure noise
            | Method::McpServerOauthLoginCompleted // §4.2 excludes `mcp.oauth.completed`
            | Method::McpServerEventStreamNotification
            | Method::AccountUpdated // §4.2 excludes `account.updated`
            | Method::AppListUpdated
            | Method::RemoteControlStatusChanged
            | Method::ExternalAgentConfigImportProgress
            | Method::ExternalAgentConfigImportCompleted
            | Method::ModelVerification
            | Method::ModelSafetyBufferingUpdated
            | Method::TurnModerationMetadata
            | Method::FuzzyFileSearchSessionUpdated
            | Method::FuzzyFileSearchSessionCompleted
            | Method::WindowsSandboxSetupCompleted
            // §4.2 excludes every `thread.realtime.*`; voice mode is out of scope (§2).
            | Method::ThreadRealtimeStarted
            | Method::ThreadRealtimeItemAdded
            | Method::ThreadRealtimeItemStarted
            | Method::ThreadRealtimeItemTranscriptDelta
            | Method::ThreadRealtimeItemCompleted
            | Method::ThreadRealtimeTranscriptDelta
            | Method::ThreadRealtimeTranscriptDone
            | Method::ThreadRealtimeOutputAudioDelta
            | Method::ThreadRealtimeSdp
            | Method::ThreadRealtimeError
            | Method::ThreadRealtimeClosed => return Ok(Vec::new()),

            // A method the generated catalogue does not contain is surfaced as a warning (§10), which never ends the turn.
            Method::Unrecognized(method) => {
                // A frame with no `params` reads `null` here; it has no detail.
                warning(format!("Unrecognised codex notification: {method}"), Some(params).filter(|params| !params.is_null()).cloned())
            }
        };
        Ok(vec![event])
    }

    fn remember_rate_limit_windows(&self, snapshot: &RateLimitSnapshot) {
        let limit_id = snapshot.limit_id.as_deref().unwrap_or("codex");
        for (slot, window) in [("primary", &snapshot.primary), ("secondary", &snapshot.secondary)] {
            let Some(window) = window else { continue };
            self.rate_limit_windows.borrow_mut().insert(
                format!("{limit_id}:{slot}"),
                RememberedRateLimitWindow { used_percent: window.used_percent, resets_at: window.resets_at.map(|resets_at| resets_at as f64) },
            );
        }
    }

    /// When the account can work again: the LATEST reset among the windows last reported exhausted (`usedPercent` >= 100). `None` when no
    /// window was reported exhausted: the reset is then unknown, never guessed.
    fn exhausted_window_resets_at(&self) -> Option<String> {
        let windows = self.rate_limit_windows.borrow();
        let exhausted = windows.values().filter(|window| window.used_percent >= 100.0).filter_map(|window| window.resets_at);
        let latest = exhausted.filter(|resets_at| resets_at.is_finite() && *resets_at > 0.0).reduce(f64::max)?;
        Date::new(latest * 1000.0).to_iso_string().ok()
    }

    /// The usage-limit `runtime.error` a failed `turn/completed` still owes, or nothing. The terminal `error` notification usually raised it
    /// already; this covers a completion that is the only evidence: a retry run on 429 that ends in a bare completion, or a completion whose
    /// own exhaustion status is 429 when the notification's was not. An explicit status on the completion decides; a missing one, or no
    /// `codexErrorInfo` at all, defers to the turn's last error notification.
    fn completion_limit(&self, turn: &Value, error_message: Option<&str>, raw: &dyn Fn() -> RuntimeEventRaw) -> Option<RuntimeEventDraft> {
        if self.turn_limit_raised.get() {
            return None;
        }
        let info = present(turn, "error").and_then(|error| present(error, "codexErrorInfo"));
        let previous = self.last_turn_error_info.borrow().clone();
        let decided_by_completion =
            info.is_some() && (exhaustion_http_status(info).is_some() || error_info_code(info) != error_info_code(previous.as_ref()));
        let evidence = if decided_by_completion { info } else { previous.as_ref() }?;
        if failure_reason_of(Some(evidence)) != Some(RuntimeFailureReason::UsageLimit) {
            return None;
        }
        self.turn_limit_raised.set(true);
        let message = presentable_error(error_message.unwrap_or("Codex usage limit reached."));
        Some(RuntimeEventDraft {
            turn_id: Some(string(turn, "id")),
            raw: Some(raw()),
            ..RuntimeEventDraft::new(RuntimeEventBody::RuntimeError(RuntimeErrorPayload {
                detail: Some(json!({ "codexErrorInfo": evidence })),
                reason: Some(RuntimeFailureReason::UsageLimit),
                resets_at: self.exhausted_window_resets_at(),
                ..RuntimeErrorPayload::new(message, error_class_of(Some(evidence)))
            }))
        })
    }

    /// Record a settled turn, evicting the oldest past the cap. A re-add moves the id to the back.
    fn remember_settled_turn(&self, turn_id: &str) {
        remember(&self.settled_turns, turn_id, SETTLED_TURNS_CAP);
    }

    /// The `compacted` thread state, with the context the thread holds now.
    fn compacted(&self) -> ThreadStateChangedPayload {
        ThreadStateChangedPayload {
            after_tokens: Some(self.usage.thread_usage().used_tokens),
            ..ThreadStateChangedPayload::new(RuntimeThreadState::Compacted)
        }
    }

    /// Close a collab child's calls `matches` picks and forget them: the child's end of each, on the child's agent id and the parent turn the
    /// call rides, as [`close_open_items`](Self::close_open_items) closes the parent's own; a collab call among them (a child prompting an
    /// agent of its own) is abandoned the same way.
    fn close_child_items(
        &self,
        status: RuntimeItemStatus,
        matches: impl Fn(&OpenChildItem) -> bool,
        raw: Option<&RuntimeEventRaw>,
    ) -> Vec<RuntimeEventDraft> {
        let picked: Vec<String> =
            self.open_child_items.borrow().iter().filter(|(_, open)| matches(open)).map(|(item_id, _)| item_id.clone()).collect();
        let mut events = Vec::new();
        for item_id in picked {
            let Some(open) = self.open_child_items.borrow_mut().shift_remove(&item_id) else { continue };
            if open.item_type == CanonicalItemType::CollabAgentToolCall {
                self.abandon_call(&item_id);
            }
            events.push(RuntimeEventDraft {
                turn_id: open.turn_id,
                item_id: Some(item_id),
                agent_id: Some(open.child_thread_id.clone()),
                provider_refs: Some(item_refs(Some(&open.child_turn_id), Some(&open.provider_item_id))),
                raw: raw.cloned(),
                ..RuntimeEventDraft::new(RuntimeEventBody::ItemCompleted(ItemLifecyclePayload {
                    status: Some(status),
                    agent_id: Some(open.child_thread_id),
                    ..ItemLifecyclePayload::new(open.item_type)
                }))
            });
        }
        events
    }

    /// Close an `agentMessage` the provider ABANDONED, the moment the next item of its turn starts (fixtures README observation 22).
    ///
    /// Codex can stream part of an `agentMessage`, drop that sampling attempt and restate it as a NEW item: no `item/completed` ever arrives
    /// for the first, and its own rollout does not keep it. Left open, it stays the turn's active message segment in ingestion, so the
    /// restatement's deltas were appended to it, under the abandoned id and with the abandoned phase. A regenerated `final_answer` glued onto
    /// `commentary` is never picked as the turn's answer, and the turn folds away with its answer inside.
    ///
    /// Scoped to `assistant_message` items of the SAME turn. Tool calls do overlap (05 starts three `exec_command` items back to back), and
    /// another turn's items are that turn's own settle to close. No other item ever starts while an `agentMessage` is open (across the capture
    /// set this fires only on 05's abandoned attempt), so it cannot cut a message that is still being written. The close is the text-less one
    /// `close_open_items` writes at `turn/completed`, only earlier: ingestion closes what was streamed and never re-emits it.
    fn close_abandoned_messages(&self, turn_id: Option<&str>, starting_item_id: &str, raw: &RuntimeEventRaw) -> Vec<RuntimeEventDraft> {
        let abandoned: Vec<String> = {
            let turns = self.open_item_turns.borrow();
            self.open_items
                .borrow()
                .iter()
                .filter(|(item_id, item_type)| {
                    **item_type == CanonicalItemType::AssistantMessage
                        && item_id.as_str() != starting_item_id
                        && turns.get(*item_id).map(String::as_str) == turn_id
                })
                .map(|(item_id, _)| item_id.clone())
                .collect()
        };
        abandoned
            .iter()
            .map(|item_id| self.close_open_item(item_id, CanonicalItemType::AssistantMessage, RuntimeItemStatus::Completed, Some(raw)))
            .collect()
    }

    /// Forget one open item and write the text-less `item.completed` that closes it.
    fn close_open_item(
        &self,
        item_id: &str,
        item_type: CanonicalItemType,
        status: RuntimeItemStatus,
        raw: Option<&RuntimeEventRaw>,
    ) -> RuntimeEventDraft {
        self.open_items.borrow_mut().shift_remove(item_id);
        let item_turn = self.open_item_turns.borrow_mut().shift_remove(item_id);
        RuntimeEventDraft {
            provider_refs: Some(item_refs(item_turn.as_deref(), Some(item_id))),
            turn_id: item_turn,
            item_id: Some(item_id.to_owned()),
            raw: raw.cloned(),
            ..RuntimeEventDraft::new(RuntimeEventBody::ItemCompleted(ItemLifecyclePayload {
                status: Some(status),
                ..ItemLifecyclePayload::new(item_type)
            }))
        }
    }

    // --- Items ---

    fn item_lifecycle(&self, phase: Phase, params: &Value, raw: &RuntimeEventRaw) -> Result<Vec<RuntimeEventDraft>> {
        let item = member(params, "item", "type")?;
        let item_id = codex_item_id(item);
        let item_type = codex_item_type(item);
        let turn_id = text(params, "turnId");
        let classified = classify_item(item, self.session_tools_server_name.borrow().as_deref());
        let mut events = Vec::new();

        // A message still open when the next item of its turn starts is one the provider abandoned (observation 22). It closes FIRST, or the
        // next message's text lands in it.
        if phase == Phase::Started {
            events.extend(self.close_abandoned_messages(turn_id, item_id, raw));
        }

        if let Some(unknown_type) = &classified.unknown_type {
            events.push(RuntimeEventDraft {
                turn_id: turn_id.filter(|_| non_empty_text(params, "threadId").is_some()).map(str::to_owned),
                raw: Some(raw.clone()),
                ..RuntimeEventDraft::new(RuntimeEventBody::RuntimeWarning(RuntimeWarningPayload {
                    message: format!("Unrecognised codex item type: {unknown_type}"),
                    detail: Some(json!({ "itemId": item_id })),
                    ..Default::default()
                }))
            });
        }

        match phase {
            Phase::Started => {
                self.open_items.borrow_mut().insert(item_id.to_owned(), classified.item_type);
                if let Some(turn_id) = turn_id {
                    self.open_item_turns.borrow_mut().insert(item_id.to_owned(), turn_id.to_owned());
                }
            }
            Phase::Completed => {
                self.open_items.borrow_mut().shift_remove(item_id);
                self.open_item_turns.borrow_mut().shift_remove(item_id);
            }
        }

        let with_base = |body: RuntimeEventBody| RuntimeEventDraft {
            turn_id: turn_id.map(str::to_owned),
            item_id: Some(item_id.to_owned()),
            provider_refs: Some(item_refs(turn_id, Some(item_id))),
            raw: Some(raw.clone()),
            ..RuntimeEventDraft::new(body)
        };

        events.push(with_base(phase.body(item_payload(classified, None))));

        // The REPLY-LESS question path (§4.5 "Two question paths"; R3 finding 3). An `agentMessage` completing with `delivery: "async"` and
        // questions is Codex asking without blocking on a JSON-RPC reply: the answer goes back as an ordinary turn, so no pending request is
        // created and the id is synthetic. Never observed in the captures, but fully typed in the bindings.
        if phase == Phase::Completed && item_type == Some("agentMessage") && text(item, "delivery") == Some("async") {
            let questions = to_async_user_input_questions(item.get("questions"));
            if !questions.is_empty() {
                events.push(RuntimeEventDraft {
                    request_id: Some(format!("codex-async:{}:{item_id}", text(params, "threadId").unwrap_or_default())),
                    // The answer is an ordinary `sendTurn`, not a protocol reply, which is exactly what makes it dismissible (§4.2).
                    ..with_base(RuntimeEventBody::UserInputRequested(UserInputRequestedPayload {
                        questions,
                        response_mode: Some(RuntimeUserInputResponseMode::Message),
                        dismissible: true,
                        is_blocking: None,
                    }))
                });
            }
        }

        // The plan item's completed text is the proposal §4.2 shows as a plan card; `item/plan/delta` streamed it, and this is the
        // authoritative final form.
        if phase == Phase::Completed && item_type == Some("plan") {
            events.push(with_base(RuntimeEventBody::TurnProposedCompleted(TurnProposedCompletedPayload {
                plan_markdown: string(item, "text"),
                plan_file_path: None,
            })));
        }

        // Compaction on this CLI is a whole extra turn signalled by this item (fixtures README observation 8), so the §4.2 `compacted` thread
        // state has to be synthesised here.
        if phase == Phase::Completed && item_type == Some("contextCompaction") {
            events.push(with_base(RuntimeEventBody::ThreadStateChanged(self.compacted())));
        }

        if item_type == Some("collabAgentToolCall") {
            self.note_collab_prompt(item, item_id);
        }

        if item_type == Some("subAgentActivity") {
            events.extend(self.sub_agent_activity(item, turn_id, raw, None));
        }

        Ok(events)
    }

    /// Remember what a collab call asked a child to do, for the start of the run it prompts ([`take_child_prompt`](Self::take_child_prompt)).
    /// `call_key` is the call as its item is keyed: the parent's own id, a child's namespaced one. Only a call that starts work
    /// ([`RUN_PROMPTING_COLLAB_TOOLS`]), only once per call, and never for a child mid-run: input to a running child joins that run, which
    /// already has its start, and must not become a LATER run's prompt.
    ///
    /// A call that ends `failed` or `interrupted` did not complete, so whether it delivered its prompt is unknown: every prompt it left waiting
    /// is dropped (another receiver's too, when one receiver's run already took its own) and the call is spent. `interrupted` needs its own
    /// clause because the server can end a call so by itself, with no Stop and no turn's end to drop anything; that end frame names the prompt
    /// and the receivers again, and would otherwise record them for the child's next run, which no call may have prompted.
    fn note_collab_prompt(&self, item: &CodexThreadItem, call_key: &str) {
        let tool = text(item, "tool").unwrap_or_default();
        if !RUN_PROMPTING_COLLAB_TOOLS.contains(&tool) {
            return;
        }
        if matches!(text(item, "status"), Some("failed" | "interrupted")) {
            self.abandon_call(call_key);
            return;
        }
        let Some(prompt) = text(item, "prompt").filter(|prompt| !str16::trim(prompt).is_empty()) else { return };
        if self.spent_calls.borrow().contains(call_key) {
            return;
        }
        if tool == "spawnAgent" {
            let mut prompts = self.spawn_prompts.borrow_mut();
            prompts.shift_remove(call_key);
            prompts.insert(call_key.to_owned(), prompt.to_owned());
            while prompts.len() > COLLAB_PROMPT_MEMORY {
                prompts.shift_remove_index(0);
            }
        }
        for receiver in item.get("receiverThreadIds").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str) {
            if !self.child_turns.borrow().contains_key(receiver) {
                let waiting = WaitingPrompt { call_id: call_key.to_owned(), prompt: prompt.to_owned() };
                self.child_prompts.borrow_mut().insert(receiver.to_owned(), waiting);
            }
        }
    }

    /// The prompt waiting for `child_thread_id`'s next start, taken so no other start carries it: the one a call addressed to the child, else,
    /// for a launch record, its own call's spawn prompt. The call is remembered as spent, so its later frames record nothing. Another receiver
    /// the same call addressed keeps its own entry, for its own start.
    fn take_child_prompt(&self, child_thread_id: &str, launch_call_id: Option<&str>) -> Option<String> {
        let addressed = self.child_prompts.borrow_mut().shift_remove(child_thread_id);
        let (call_id, prompt) = match addressed {
            Some(waiting) => (waiting.call_id, waiting.prompt),
            None => {
                let call_id = launch_call_id?;
                (call_id.to_owned(), self.spawn_prompts.borrow().get(call_id).cloned()?)
            }
        };
        self.spawn_prompts.borrow_mut().shift_remove(&call_id);
        self.remember_spent_call(&call_id);
        Some(prompt)
    }

    /// A collab call that will prompt no run: it ended `failed` or `interrupted` ([`note_collab_prompt`](Self::note_collab_prompt)), or a
    /// turn's end closed it with no end of its own, the Stop of a running turn among them. What it left waiting is dropped and the call is
    /// spent, so an end of its own arriving later records nothing either.
    fn abandon_call(&self, call_key: &str) {
        self.drop_call_prompts(call_key);
        self.remember_spent_call(call_key);
    }

    /// Drop every prompt `call_id` left waiting: its spawn's, and each receiver's.
    fn drop_call_prompts(&self, call_id: &str) {
        self.spawn_prompts.borrow_mut().shift_remove(call_id);
        self.child_prompts.borrow_mut().retain(|_, waiting| waiting.call_id != call_id);
    }

    /// Oldest first out, so the memory stays within [`COLLAB_PROMPT_MEMORY`].
    fn remember_spent_call(&self, call_id: &str) {
        remember(&self.spent_calls, call_id, COLLAB_PROMPT_MEMORY);
    }

    // --- Collab children ---

    /// A notification about a collab CHILD thread (R3 finding 2).
    ///
    /// Three routes, and the default is deliberately `Parent`: §4.5's "Trap" records that *two shipped bugs came from a catch-all*, so an
    /// unknown method is forwarded and surfaced rather than swallowed.
    fn child_notification(&self, method: &str, child_thread_id: &str, params: &Value) -> Result<Vec<RuntimeEventDraft>> {
        match route_codex_child_notification(method) {
            CodexChildNotificationRoute::Drop => Ok(Vec::new()),
            CodexChildNotificationRoute::AgentEvent => self.child_agent_event(method, child_thread_id, params, &raw_notification(method, params)),
            // Parent-owned (`serverRequest/resolved`, warnings) or a method this build has never seen: the ordinary match either maps it or
            // surfaces it as a `runtime.warning`.
            CodexChildNotificationRoute::Parent => self.notification_for_own_thread(method, params),
        }
    }

    /// A child's own lifecycle becomes `task.*` rows on the child's agent id, and its calls its own item rows
    /// ([`child_item_events`](Self::child_item_events)): it must never touch the parent's active turn, usage baseline or thread state.
    fn child_agent_event(&self, method: &str, child_thread_id: &str, params: &Value, raw: &RuntimeEventRaw) -> Result<Vec<RuntimeEventDraft>> {
        use RuntimeEventBody as Body;
        let linkage = self.child_linkage(child_thread_id);
        let task_id = || child_thread_id.to_owned();
        // A tick's `description` is the agent's NAME: ingestion titles the row with it and the roster takes that title, exactly as Claude's
        // `task_progress` rows carry the task's description. What the agent is doing now rides `summary`. Unnamed (a launch this session never
        // saw), a tick names nothing and the start's name stands.
        let name = linkage.title.clone().unwrap_or_default();
        let with_base =
            |body: Body| RuntimeEventDraft { agent_id: Some(task_id()), raw: Some(raw.clone()), ..RuntimeEventDraft::new(body) };

        match method {
            "turn/started" => {
                let turn_id = string(member(params, "turn", "id")?, "id");
                // The child's own turn is what says it works again; an `interacted` record is not. With no turn in progress, it is a NEW run
                // when the child settled one before or this session never saw it launched, and the run starts again under a new launch id, before
                // its first row: the roster reopens a settled agent only on a start naming a different id, and a progress row, replaced in place
                // at its FIRST position, reopens nothing.
                let launch = self.launched_children.borrow().get(child_thread_id).cloned();
                let relaunch = !self.child_turns.borrow().contains_key(child_thread_id)
                    && (self.settled_children.borrow().contains(child_thread_id) || launch.is_none());
                // Whatever prompted this run is taken now: a new run's start carries it, and the launch's own first turn, whose start the launch
                // record already wrote, drops it, so no LATER run ever carries it.
                let prompt = self.take_child_prompt(child_thread_id, None);
                // Remembered so Stop can interrupt the fleet before the parent (§4.5 step 3): the child turn id exists nowhere else.
                self.child_turns.borrow_mut().insert(task_id(), turn_id.clone());
                self.settled_children.borrow_mut().shift_remove(child_thread_id);
                self.child_answers.borrow_mut().shift_remove(child_thread_id);
                self.end_recorded.borrow_mut().shift_remove(child_thread_id);
                let mut events = Vec::new();
                if relaunch {
                    self.relaunched_turns.borrow_mut().insert(task_id());
                    if let Some(launch) = &launch {
                        // The parent turn that re-engaged it has subagents too.
                        self.known_agent_paths.borrow_mut().insert(launch.agent_path.clone());
                    }
                    events.push(with_base(Body::TaskStarted(TaskStartedPayload {
                        linkage: TaskAgentLinkage { tool_use_id: Some(format!("codex-run:{turn_id}")), ..linkage.clone() },
                        task_id: task_id(),
                        description: Some(launch.map_or_else(|| format!("agent {child_thread_id}"), |launch| launch.title)),
                        is_backgrounded: None,
                        prompt,
                    })));
                }
                events.push(with_base(Body::TaskProgress(TaskProgressPayload {
                    linkage,
                    task_id: task_id(),
                    description: name,
                    status: Some(RuntimeTaskStatus::Running),
                    ..Default::default()
                })));
                Ok(events)
            }
            "turn/completed" => {
                self.child_turns.borrow_mut().shift_remove(child_thread_id);
                self.relaunched_turns.borrow_mut().shift_remove(child_thread_id);
                self.settled_children.borrow_mut().insert(task_id());
                let turn = member(params, "turn", "status")?;
                let turn_id = string(turn, "id");
                let state = turn_state(text(turn, "status"));
                let interrupted = matches!(state, RuntimeTurnState::Interrupted | RuntimeTurnState::Cancelled);
                // The run's end record came first and said how it ended: nothing more to say about the run but the calls it left open.
                let ended = self.end_recorded.borrow().contains(child_thread_id);
                // A turn the provider abandoned leaves its in-progress items with no `item/completed` of their own (R3 finding 1): a child's as
                // the parent's, and closed by the same rule, before the task row.
                let mut events = self.close_child_items(
                    if interrupted { RuntimeItemStatus::Failed } else { RuntimeItemStatus::Completed },
                    |open| open.child_thread_id == child_thread_id && open.child_turn_id == turn_id,
                    Some(raw),
                );
                if !ended {
                    let status = if state == RuntimeTurnState::Completed { RuntimeTaskStatus::Idle } else { RuntimeTaskStatus::Interrupted };
                    events.push(with_base(Body::TaskUpdated(TaskUpdatedPayload {
                        linkage,
                        task_id: task_id(),
                        status: Some(status),
                        ..Default::default()
                    })));
                }
                Ok(events)
            }
            "thread/closed" => {
                self.child_turns.borrow_mut().shift_remove(child_thread_id);
                self.relaunched_turns.borrow_mut().shift_remove(child_thread_id);
                self.settled_children.borrow_mut().insert(task_id());
                // A closed thread runs nothing: a call it left open was cut short.
                let mut events = self.close_child_items(RuntimeItemStatus::Failed, |open| open.child_thread_id == child_thread_id, Some(raw));
                events.push(with_base(Body::TaskCompleted(TaskCompletedPayload {
                    linkage,
                    ..TaskCompletedPayload::new(child_thread_id, RuntimeTaskCompletedStatus::Completed)
                })));
                Ok(events)
            }
            "error" => {
                let error = member(params, "error", "message")?;
                Ok(vec![with_base(Body::TaskProgress(TaskProgressPayload {
                    linkage,
                    task_id: task_id(),
                    description: name,
                    error: Some(presentable_error(text(error, "message").unwrap_or_default())),
                    ..Default::default()
                }))])
            }
            "item/started" | "item/completed" => {
                let item = member(params, "item", "type")?;
                let item_id = codex_item_id(item);
                let item_type = codex_item_type(item);
                let classified = classify_item(item, self.session_tools_server_name.borrow().as_deref());
                if item_type == Some("collabAgentToolCall") {
                    // A child spawning or prompting an agent of its own: the grandchild's start carries it, as the parent's calls give theirs.
                    // Keyed as its item is, so the child's turn's end can abandon it by that key.
                    self.note_collab_prompt(item, &child_item_id(child_thread_id, item_id));
                }
                let phase = if method == "item/started" { Phase::Started } else { Phase::Completed };
                let is_call = classified.item_type.tool_lifecycle().is_some();
                if phase == Phase::Completed && item_type == Some("agentMessage") {
                    let answer = str16::trim(text(item, "text").unwrap_or_default());
                    if !answer.is_empty() {
                        self.child_answers.borrow_mut().insert(task_id(), answer.to_owned());
                    }
                }
                if is_call && phase == Phase::Completed {
                    *self.child_tool_uses.borrow_mut().entry(task_id()).or_insert(0) += 1;
                }
                let mut events = Vec::new();
                // A child's own launch record for an agent of ITS own: the grandchild's start, owned by this child.
                if item_type == Some("subAgentActivity") && text(item, "agentThreadId") != Some(child_thread_id) {
                    let active_turn_id = self.active_turn_id.borrow().clone();
                    events.extend(self.sub_agent_activity(item, active_turn_id.as_deref(), raw, Some(child_thread_id)));
                }
                // The roster's tick: the call the agent is running, and its tool. Its messages, reasoning and bookkeeping items name no activity,
                // and a tick is the agent's ONE progress row (replaced in place), so a bare one would blank the last tool: they get none.
                let tick = is_call.then(|| {
                    with_base(Body::TaskProgress(TaskProgressPayload {
                        linkage,
                        task_id: task_id(),
                        description: name,
                        summary: classified.title.clone().filter(|_| phase == Phase::Started),
                        last_tool_name: Some(child_tool_name(&classified)),
                        ..Default::default()
                    }))
                });
                events.extend(self.child_item_events(phase, child_thread_id, text(params, "turnId"), item_id, classified, raw));
                events.extend(tick);
                Ok(events)
            }
            "item/fileChange/patchUpdated" => Ok(vec![self.child_call_draft(
                Body::ItemUpdated(ItemLifecyclePayload {
                    status: Some(RuntimeItemStatus::InProgress),
                    data: Some(params.clone()),
                    agent_id: Some(task_id()),
                    ..ItemLifecyclePayload::new(CanonicalItemType::FileChange)
                }),
                child_thread_id,
                text(params, "turnId"),
                text(params, "itemId").unwrap_or_default(),
                raw,
            )]),
            "item/mcpToolCall/progress" => {
                // The parent's own MCP progress is ephemeral (no task, so ingestion writes no row); a child's is the child's heartbeat (its
                // task), so it persists as the agent's "what it is doing now", named by the call.
                let provider_item_id = text(params, "itemId").unwrap_or_default();
                let item_id = child_item_id(child_thread_id, provider_item_id);
                let title = self.open_child_items.borrow().get(&item_id).and_then(|open| open.title.clone());
                Ok(vec![self.child_call_draft(
                    Body::ToolProgress(ToolProgressPayload {
                        tool_use_id: item_id,
                        tool_name: title,
                        summary: non_empty_text(params, "message"),
                        task_id: Some(task_id()),
                        ..Default::default()
                    }),
                    child_thread_id,
                    text(params, "turnId"),
                    provider_item_id,
                    raw,
                )])
            }
            "item/commandExecution/outputDelta" | "item/fileChange/outputDelta" => {
                let stream_kind = if method == "item/commandExecution/outputDelta" {
                    RuntimeContentStreamKind::CommandOutput
                } else {
                    RuntimeContentStreamKind::FileChangeOutput
                };
                Ok(vec![self.child_call_draft(
                    Body::ContentDelta(ContentDeltaPayload::new(stream_kind, text(params, "delta").unwrap_or_default())),
                    child_thread_id,
                    text(params, "turnId"),
                    text(params, "itemId").unwrap_or_default(),
                    raw,
                )])
            }
            "thread/tokenUsage/updated" => {
                // The child's own spend: the roster's usage, never the parent's meter. `total` is the child thread's running total, which the
                // roster keeps the largest of.
                let total = member(member(params, "tokenUsage", "total")?, "total", "totalTokens")?;
                let count = |key: &str| total.get(key).and_then(json::int);
                Ok(vec![with_base(Body::TaskProgress(TaskProgressPayload {
                    linkage,
                    // No name here: a tick with one writes a progress row too, which would replace the last tool. The linkage carries the title.
                    task_id: task_id(),
                    description: String::new(),
                    usage: Some(RuntimeTaskUsage {
                        total_tokens: count("totalTokens").unwrap_or(0),
                        input_tokens: count("inputTokens"),
                        cached_input_tokens: count("cachedInputTokens"),
                        output_tokens: count("outputTokens"),
                        reasoning_output_tokens: count("reasoningOutputTokens"),
                        tool_uses: self.child_tool_uses.borrow().get(child_thread_id).copied(),
                        duration_ms: None,
                    }),
                    ..Default::default()
                }))])
            }
            // `thread/status/changed`, `thread/settings/updated`, `model/rerouted`: the child is live, but none of it belongs on the parent's
            // timeline and none of it carries a roster field we publish.
            _ => Ok(Vec::new()),
        }
    }

    /// The roster linkage every row about a collab child repeats: its launch's name and path when this session saw the launch record, so no
    /// row of it reads nameless.
    fn child_linkage(&self, child_thread_id: &str) -> TaskAgentLinkage {
        let launch = self.launched_children.borrow().get(child_thread_id).cloned();
        let (agent_path, title, parent_agent_id) =
            launch.map_or((None, None, None), |launch| (Some(launch.agent_path), Some(launch.title), launch.parent_agent_id));
        TaskAgentLinkage { agent_path, title, parent_agent_id, ..subagent_linkage(child_thread_id) }
    }

    /// A collab child's call as the child's own tool row: its `item/started` and `item/completed` become `item.*` events exactly as the
    /// parent's do ([`item_lifecycle`](Self::item_lifecycle)), stamped with the child's agent id on the envelope AND the payload, under the
    /// child's namespaced id ([`child_item_id`]).
    ///
    /// Only a call is a row. The child's text streams stay chatter (`child_routing.rs`), so its message and reasoning items would be empty rows,
    /// and the parent-only extras of `item_lifecycle` (a plan proposal, a compaction marker, an async question, a `subAgentActivity` task) would
    /// rewrite the PARENT's thread; those items stay roster ticks. The child's approvals stay the parent's to answer.
    fn child_item_events(
        &self,
        phase: Phase,
        child_thread_id: &str,
        child_turn_id: Option<&str>,
        provider_item_id: &str,
        classified: ClassifiedItem,
        raw: &RuntimeEventRaw,
    ) -> Option<RuntimeEventDraft> {
        classified.item_type.tool_lifecycle()?;
        let (item_type, title) = (classified.item_type, classified.title.clone());
        let body = phase.body(item_payload(classified, Some(child_thread_id)));
        let draft = self.child_call_draft(body, child_thread_id, child_turn_id, provider_item_id, raw);
        let item_id = child_item_id(child_thread_id, provider_item_id);
        match phase {
            Phase::Started => {
                let open = OpenChildItem {
                    child_thread_id: child_thread_id.to_owned(),
                    child_turn_id: child_turn_id.unwrap_or_default().to_owned(),
                    item_type,
                    turn_id: draft.turn_id.clone(),
                    provider_item_id: provider_item_id.to_owned(),
                    title,
                };
                self.open_child_items.borrow_mut().insert(item_id, open);
            }
            Phase::Completed => {
                self.open_child_items.borrow_mut().shift_remove(&item_id);
            }
        }
        Some(draft)
    }

    /// `body` in the envelope every row of a collab child's call carries: the namespaced item id, the child as owner, and the parent turn the
    /// call started in (recorded at its `item/started`, else the parent turn live now), never the child's own turn, which stays in
    /// `providerRefs` with the provider's item id.
    fn child_call_draft(
        &self,
        body: RuntimeEventBody,
        child_thread_id: &str,
        child_turn_id: Option<&str>,
        provider_item_id: &str,
        raw: &RuntimeEventRaw,
    ) -> RuntimeEventDraft {
        let item_id = child_item_id(child_thread_id, provider_item_id);
        let started_in = self.open_child_items.borrow().get(&item_id).map(|open| open.turn_id.clone());
        RuntimeEventDraft {
            turn_id: started_in.unwrap_or_else(|| self.active_turn_id.borrow().clone()),
            item_id: Some(item_id),
            agent_id: Some(child_thread_id.to_owned()),
            provider_refs: Some(item_refs(child_turn_id, Some(provider_item_id))),
            raw: Some(raw.clone()),
            ..RuntimeEventDraft::new(body)
        }
    }

    /// `subAgentActivity` → the §4.2 task events.
    ///
    /// **The trap (§4.5).** Codex emits `subAgentActivity {agentPath:"/root"}` *about the root thread*; registering that as its own child made
    /// threads hang "working" forever. The root path is therefore never a task.
    ///
    /// The launch record's start carries a launch id (`codex-launch:<item id>`), so a later run of the child, which starts under its own turn's
    /// id ([`child_agent_event`](Self::child_agent_event)), names a DIFFERENT one, the only start the roster reopens a settled agent on.
    /// `interacted` is no evidence of a run (`send_message` "does not trigger a new turn"), so its row carries no status: a `running` there put
    /// the agent back in the liveness registry with nothing left to take it out.
    fn sub_agent_activity(
        &self,
        item: &CodexThreadItem,
        turn_id: Option<&str>,
        raw: &RuntimeEventRaw,
        parent_agent_id: Option<&str>,
    ) -> Option<RuntimeEventDraft> {
        use RuntimeEventBody as Body;
        let agent_path = string(item, "agentPath");
        if is_root_agent_path(&agent_path) {
            return None;
        }
        let provider_item_id = codex_item_id(item);
        let agent_thread_id = string(item, "agentThreadId");
        let kind = item.get("kind").map_or_else(|| "undefined".to_owned(), json::string);
        let record_key = format!("{}:{provider_item_id}:{kind}", parent_agent_id.unwrap_or_default());
        if self.seen_agent_records.borrow().contains(&record_key) {
            return None;
        }
        remember(&self.seen_agent_records, &record_key, COLLAB_PROMPT_MEMORY);
        let title = agent_name_from_path(&agent_path);
        let linkage = TaskAgentLinkage {
            agent_path: Some(agent_path.clone()),
            title: Some(title.clone()),
            parent_agent_id: parent_agent_id.map(str::to_owned),
            ..subagent_linkage(&agent_thread_id)
        };
        // A child's record names the child's own item, which may collide with the parent's ids: namespaced as its calls are.
        let item_id = parent_agent_id.map_or_else(|| provider_item_id.to_owned(), |parent| child_item_id(parent, provider_item_id));
        let with_base = |body: Body| {
            Some(RuntimeEventDraft {
                turn_id: turn_id.map(str::to_owned),
                item_id: Some(item_id.clone()),
                agent_id: Some(agent_thread_id.clone()),
                provider_refs: Some(item_refs(turn_id, Some(provider_item_id))),
                raw: Some(raw.clone()),
                ..RuntimeEventDraft::new(body)
            })
        };

        match kind.as_str() {
            "started" => {
                self.known_agent_paths.borrow_mut().insert(agent_path.clone());
                let launched = LaunchedChild { agent_path, title: title.clone(), parent_agent_id: parent_agent_id.map(str::to_owned) };
                self.launched_children.borrow_mut().insert(agent_thread_id.clone(), launched);
                // The spawn's prompt, when its call was read first: by the child it named, or by this record's own id, which is the spawn call's.
                let prompt = self.take_child_prompt(&agent_thread_id, Some(provider_item_id));
                with_base(Body::TaskStarted(TaskStartedPayload {
                    linkage: TaskAgentLinkage { tool_use_id: Some(format!("codex-launch:{provider_item_id}")), ..linkage },
                    task_id: agent_thread_id.clone(),
                    description: Some(title),
                    is_backgrounded: None,
                    prompt,
                }))
            }
            "interacted" => with_base(Body::TaskProgress(TaskProgressPayload {
                linkage,
                task_id: agent_thread_id.clone(),
                description: title,
                ..Default::default()
            })),
            "interrupted" | "completed" => {
                self.known_agent_paths.borrow_mut().shift_remove(&agent_path);
                self.settled_children.borrow_mut().insert(agent_thread_id.clone());
                if self.relaunched_turns.borrow().contains(&agent_thread_id) {
                    return None; // about the run before (`relaunched_turns`)
                }
                self.end_recorded.borrow_mut().insert(agent_thread_id.clone());
                // The child's last message is its answer: the agent's result, unless the run was cut short.
                let answer = self.child_answers.borrow_mut().shift_remove(&agent_thread_id);
                let (status, summary) = if kind == "completed" {
                    (RuntimeTaskCompletedStatus::Completed, answer)
                } else {
                    (RuntimeTaskCompletedStatus::Stopped, None)
                };
                with_base(Body::TaskCompleted(TaskCompletedPayload {
                    linkage,
                    summary,
                    ..TaskCompletedPayload::new(agent_thread_id.clone(), status)
                }))
            }
            unknown => with_base(Body::RuntimeWarning(RuntimeWarningPayload {
                message: format!("Unrecognised subAgentActivity kind: {unknown}"),
                ..Default::default()
            })),
        }
    }
}

/// Which end of an item's life a notification is about.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Started,
    Completed,
}

impl Phase {
    /// The `item.*` event of this end.
    const fn body(self, payload: ItemLifecyclePayload) -> RuntimeEventBody {
        match self {
            Self::Started => RuntimeEventBody::ItemStarted(payload),
            Self::Completed => RuntimeEventBody::ItemCompleted(payload),
        }
    }
}

// --- Reading a frame ---

fn raw_notification(method: &str, params: &Value) -> RuntimeEventRaw {
    RuntimeEventRaw { source: CODEX_RAW_NOTIFICATION, method: Some(method.to_owned()), message_type: None, payload: params.clone() }
}

/// `value[key]` where TS goes on to read `[next]` of it: the `TypeError` it throws on a frame that lacks it.
fn member<'a>(value: &'a Value, key: &str, next: &str) -> Result<&'a Value> {
    present(value, key).ok_or_else(|| {
        // A `value` that is no object is a frame without `params`.
        let next = if value.is_null() { key } else { next };
        let found = if value.get(key).is_some() { "null" } else { "undefined" };
        Error::type_error(format!("Cannot read properties of {found} (reading '{next}')"))
    })
}

/// `value[key]`, empty when it is not a string.
fn string(value: &Value, key: &str) -> String {
    text(value, key).unwrap_or_default().to_owned()
}

/// `value[key]` when it is a string with something in it.
fn non_empty_text(value: &Value, key: &str) -> Option<String> {
    text(value, key).filter(|text| !text.is_empty()).map(str::to_owned)
}

fn item_refs(turn_id: Option<&str>, item_id: Option<&str>) -> ProviderRefs {
    ProviderRefs { provider_turn_id: turn_id.map(str::to_owned), provider_item_id: item_id.map(str::to_owned), provider_request_id: None }
}

/// `thread/tokenUsage/updated` as the usage tracker takes it: a breakdown or a count the frame lacks is zero, not the whole frame lost.
fn token_usage_notification(params: &Value) -> Result<ThreadTokenUsageUpdatedNotification> {
    let usage = member(params, "tokenUsage", "total")?;
    let breakdown = |key: &str| {
        let count = |name: &str| usage.get(key).and_then(|value| value.get(name)).and_then(json::int).unwrap_or(0);
        TokenUsageBreakdown {
            total_tokens: count("totalTokens"),
            input_tokens: count("inputTokens"),
            cached_input_tokens: count("cachedInputTokens"),
            cache_write_input_tokens: count("cacheWriteInputTokens"),
            output_tokens: count("outputTokens"),
            reasoning_output_tokens: count("reasoningOutputTokens"),
        }
    };
    Ok(ThreadTokenUsageUpdatedNotification {
        thread_id: string(params, "threadId"),
        turn_id: string(params, "turnId"),
        token_usage: ThreadTokenUsage {
            total: breakdown("total"),
            last: breakdown("last"),
            model_context_window: usage.get("modelContextWindow").and_then(json::int),
        },
    })
}

/// What the windows are read from; the rest of the snapshot (credits, plan, spend control) is nobody's here.
fn rate_limit_snapshot(value: &Value) -> RateLimitSnapshot {
    let window = |key: &str| {
        present(value, key).map(|window| RateLimitWindow {
            used_percent: window.get("usedPercent").and_then(json::num).unwrap_or(f64::NAN),
            window_duration_mins: window.get("windowDurationMins").and_then(json::int),
            resets_at: window.get("resetsAt").and_then(json::int),
        })
    };
    RateLimitSnapshot {
        limit_id: text(value, "limitId").map(str::to_owned),
        limit_name: text(value, "limitName").map(str::to_owned),
        primary: window("primary"),
        secondary: window("secondary"),
        ..Default::default()
    }
}

/// Put `id` at the back of `memory` (a re-add moves it there) and evict the oldest past `cap`.
fn remember(memory: &RefCell<IndexSet<String>>, id: &str, cap: usize) {
    let mut memory = memory.borrow_mut();
    memory.shift_remove(id);
    memory.insert(id.to_owned());
    while memory.len() > cap {
        memory.shift_remove_index(0);
    }
}

// --- Request classification (§4.3) ---

/// The reply-less path's questions (§4.5; R3 finding 3).
///
/// `AsyncUserInputQuestion` is `{title, options: Array<string> | null}`, a DIFFERENT shape from the RPC path's `{id, header, question,
/// options:[{label, description}]}`. There is no id on the wire, so the title is the id (the answer is prose in a follow-up turn, not a keyed
/// reply), and an option is a bare string with no description of its own.
fn to_async_user_input_questions(questions: Option<&Value>) -> Vec<UserInputQuestion> {
    let questions = questions.and_then(Value::as_array).map_or(&[][..], Vec::as_slice);
    let titled = questions.iter().filter_map(|question| {
        let title = str16::trim(text(question, "title")?);
        (!title.is_empty()).then_some((title, question.get("options").and_then(Value::as_array)))
    });
    titled
        .map(|(title, options)| UserInputQuestion {
            id: title.to_owned(),
            header: title.to_owned(),
            question: title.to_owned(),
            options: options
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(str16::trim)
                .filter(|label| !label.is_empty())
                .map(|label| UserInputQuestionOption { label: label.to_owned(), ..Default::default() })
                .collect(),
            // Answered in prose, so free text is always allowed.
            allow_custom_answer: Some(true),
            multi_select: Some(false),
            ..Default::default()
        })
        .collect()
}

/// Server→client request method → §4.3's canonical request type.
pub fn canonical_request_type(method: &str) -> CanonicalRequestType {
    match method {
        "item/commandExecution/requestApproval" => CanonicalRequestType::CommandExecutionApproval,
        "item/fileChange/requestApproval" => CanonicalRequestType::FileChangeApproval,
        "mcpServer/elicitation/request" => CanonicalRequestType::McpElicitationApproval,
        "item/permissions/requestApproval" => CanonicalRequestType::PermissionApproval,
        "item/tool/requestUserInput" => CanonicalRequestType::ToolUserInput,
        "item/tool/call" => CanonicalRequestType::DynamicToolCall,
        "account/chatgptAuthTokens/refresh" => CanonicalRequestType::AuthTokensRefresh,
        "applyPatchApproval" => CanonicalRequestType::ApplyPatchApproval,
        "execCommandApproval" => CanonicalRequestType::ExecCommandApproval,
        _ => CanonicalRequestType::Unknown,
    }
}

/// What [`goal_updated_events`] puts on the event.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct GoalUpdatedEventsOptions {
    /// The provider's turn; `None` or empty names none.
    pub turn_id: Option<String>,
    pub raw: Option<RuntimeEventRaw>,
}

/// The `thread.goal.updated` for a change the tracker decided is news, or nothing when it decided none is. `turn_id` is the provider's: a
/// progress flush or a turn-stop update names its turn, a set or a snapshot names none. A row taken from a response to one of our own requests
/// carries no `raw`: the frame is in `raw.ndjson` either way, and it is not a notification.
pub fn goal_updated_events(payload: Option<GoalUpdatedPayload>, options: GoalUpdatedEventsOptions) -> Vec<RuntimeEventDraft> {
    let Some(payload) = payload else { return Vec::new() };
    let turn_id = options.turn_id.filter(|turn_id| !turn_id.is_empty());
    let provider_refs = turn_id.clone().map(|turn_id| ProviderRefs { provider_turn_id: Some(turn_id), ..Default::default() });
    vec![RuntimeEventDraft { turn_id, provider_refs, raw: options.raw, ..RuntimeEventDraft::new(RuntimeEventBody::ThreadGoalUpdated(payload)) }]
}

// --- Small helpers ---

/// The linkage of any row about the agent of this thread, unnamed.
fn subagent_linkage(agent_thread_id: &str) -> TaskAgentLinkage {
    TaskAgentLinkage {
        task_type: Some("subagent".to_owned()),
        agent_kind: Some(TaskAgentKind::Agent),
        agent_id: Some(agent_thread_id.to_owned()),
        ..Default::default()
    }
}

/// An `item.*` payload from its classification: the parent's own items and a collab child's alike, the child's with its `agentId`.
/// `truncated` says the item's `data` keeps only a head of its output (`items.rs`, `COMMAND_OUTPUT_MAX_BYTES`).
fn item_payload(classified: ClassifiedItem, agent_id: Option<&str>) -> ItemLifecyclePayload {
    ItemLifecyclePayload {
        status: classified.status,
        title: classified.title,
        detail: classified.detail,
        data: classified.data,
        truncated: classified.truncated.then_some(true),
        agent_id: agent_id.map(str::to_owned),
        ..ItemLifecyclePayload::new(classified.item_type)
    }
}

fn thread_state_of(status: &Value) -> RuntimeThreadState {
    match text(status, "type") {
        Some("idle") => RuntimeThreadState::Idle,
        Some("systemError") => RuntimeThreadState::Error,
        // `notLoaded`, `active`, and one this build does not know.
        _ => RuntimeThreadState::Active,
    }
}

fn turn_state(status: Option<&str>) -> RuntimeTurnState {
    match status {
        Some("failed") => RuntimeTurnState::Failed,
        Some("interrupted") => RuntimeTurnState::Interrupted,
        // `completed`; and a `turn/completed` that still claims `inProgress`, a protocol contradiction: settle it rather than leaving the turn
        // live for ever.
        _ => RuntimeTurnState::Completed,
    }
}

/// Codex's error `message` is frequently a **JSON string**, not prose (fixtures README observation 13), so it needs a second parse before it is
/// presentable, and it may not be JSON at all.
pub fn presentable_error(message: &str) -> String {
    let trimmed = str16::trim(message);
    if !trimmed.starts_with('{') && !trimmed.starts_with('[') {
        return truncate(trimmed);
    }
    let parsed = json::parse(trimmed).ok();
    truncate(parsed.as_ref().and_then(extract_message).unwrap_or(trimmed))
}

fn extract_message(value: &Value) -> Option<&str> {
    if let Some(message) = text(value, "message").filter(|message| !message.is_empty()) {
        return Some(message);
    }
    extract_message(value.get("error").filter(|error| error.is_object() || error.is_array())?)
}

/// The unknown-method error enumerates the entire ~8 KB client-request catalogue; never log or surface one verbatim (fixtures README
/// observation 13).
const MAX_ERROR_CHARS: usize = 600;

fn truncate(value: &str) -> String {
    if str16::len(value) <= MAX_ERROR_CHARS { value.to_owned() } else { format!("{}…", str16::slice(value, 0, MAX_ERROR_CHARS as i64 - 1)) }
}

/// The `codexErrorInfo` variant's name: the string itself, or the object's one key.
fn error_info_code(info: Option<&Value>) -> Option<&str> {
    match info? {
        Value::String(code) => Some(code),
        info => info.as_object()?.keys().next().map(String::as_str),
    }
}

// Adapted from T3 Code (MIT): apps/server/src/orchestration-v2/Adapters/CodexAdapterV2.ts
/// Retry exhaustion says why it failed only through the last attempt's HTTP status: `responseTooManyFailedAttempts {httpStatusCode}`. `None`
/// when the info is another variant or the status is unknown.
fn exhaustion_http_status(info: Option<&Value>) -> Option<f64> {
    info?.get("responseTooManyFailedAttempts")?.get("httpStatusCode").and_then(json::num)
}

/// The account failure a TERMINAL error names (workflows §5.4), read off `codexErrorInfo` alone, never the message. A connection failure the
/// server stamped 401 is a refused login too. Retries exhausted on 429 are a usage or rate limit; exhaustion on any other status stays a
/// transport failure with no reason.
fn failure_reason_of(info: Option<&Value>) -> Option<RuntimeFailureReason> {
    let info = info?;
    let Some(code) = info.as_str() else {
        if exhaustion_http_status(Some(info)) == Some(429.0) {
            return Some(RuntimeFailureReason::UsageLimit);
        }
        let status = info.as_object()?.values().next()?.get("httpStatusCode").and_then(json::num);
        return (status == Some(401.0)).then_some(RuntimeFailureReason::Auth);
    };
    match code {
        "usageLimitExceeded" | "rateLimitExceeded" | "sessionBudgetExceeded" => Some(RuntimeFailureReason::UsageLimit),
        "unauthorized" => Some(RuntimeFailureReason::Auth),
        // "Selected model is at capacity": the provider's, not the account's.
        "serverOverloaded" => Some(RuntimeFailureReason::Overloaded),
        _ => None,
    }
}

fn error_class_of(info: Option<&Value>) -> RuntimeErrorClass {
    let Some(info) = info else { return RuntimeErrorClass::Unknown };
    let Some(code) = info.as_str() else {
        let has = |key: &str| info.get(key).is_some();
        if has("httpConnectionFailed") || has("responseStreamConnectionFailed") {
            return RuntimeErrorClass::TransportError;
        }
        if exhaustion_http_status(Some(info)) == Some(429.0) {
            // A limit, like `usageLimitExceeded`: the transport worked.
            return RuntimeErrorClass::ProviderError;
        }
        if has("responseStreamDisconnected") || has("responseTooManyFailedAttempts") {
            return RuntimeErrorClass::TransportError;
        }
        return RuntimeErrorClass::ProviderError;
    };
    match code {
        "unauthorized" | "cyberPolicy" | "misalignmentPolicyViolation" | "sandboxError" => RuntimeErrorClass::PermissionError,
        "badRequest" => RuntimeErrorClass::ValidationError,
        "other" => RuntimeErrorClass::Unknown,
        // `internalServerError`, `serverOverloaded`, the limits, `contextWindowExceeded`, `threadRollbackFailed`, and one this build does not
        // know.
        _ => RuntimeErrorClass::ProviderError,
    }
}

/// The root thread's own path. `subAgentActivity {agentPath:"/root"}` is ABOUT the root thread and must never become a child task (§4.5
/// "Trap").
fn is_root_agent_path(path: &str) -> bool {
    matches!(str16::trim(path), "" | "/" | "/root")
}

/// The tool a child's call ran, as the roster's "last tool" line names it.
fn child_tool_name(classified: &ClassifiedItem) -> String {
    let title = || classified.title.clone();
    match classified.item_type {
        CanonicalItemType::CommandExecution => "Shell".to_owned(),
        CanonicalItemType::FileChange => "Edit".to_owned(),
        CanonicalItemType::WebSearch => "Web search".to_owned(),
        CanonicalItemType::ImageView => "View image".to_owned(),
        CanonicalItemType::ImageGeneration => "Generate image".to_owned(),
        CanonicalItemType::CollabAgentToolCall => title().unwrap_or_else(|| "Agent".to_owned()),
        CanonicalItemType::McpToolCall | CanonicalItemType::DynamicToolCall => title().unwrap_or_else(|| classified.item_type.to_string()),
        item_type => item_type.to_string(),
    }
}

/// The last non-empty segment of a `/` path.
fn last_segment(path: &str) -> Option<&str> {
    path.rsplit('/').find(|part| !part.is_empty())
}

fn agent_name_from_path(path: &str) -> String {
    last_segment(path).unwrap_or(path).to_owned()
}

/// A hook has no name field; its source path is what identifies it to a user.
fn hook_name(run: &Value) -> String {
    text(run, "sourcePath").and_then(last_segment).map_or_else(|| string(run, "handlerType"), str::to_owned)
}

fn hook_outcome(status: Option<&str>) -> HookOutcome {
    match status {
        Some("failed" | "blocked") => HookOutcome::Error,
        Some("stopped") => HookOutcome::Cancelled,
        // `completed`; and a completion notification that still says `running`, a contradiction: success rather than leaving the row live.
        _ => HookOutcome::Success,
    }
}

fn hook_stderr(run: &Value) -> Option<String> {
    let entries = run.get("entries").and_then(Value::as_array).map_or(&[][..], Vec::as_slice);
    let lines: Vec<&str> = entries
        .iter()
        .filter(|entry| matches!(text(entry, "kind"), Some("error" | "warning")))
        .filter_map(|entry| text(entry, "text").filter(|text| !text.is_empty()))
        .collect();
    if lines.is_empty() { non_empty_text(run, "statusMessage") } else { Some(lines.join("\n")) }
}

#[cfg(test)]
#[path = "replay_test.rs"]
mod replay_test;

#[cfg(test)]
#[path = "goal_test.rs"]
mod goal_test;

#[cfg(test)]
#[path = "child_items_test.rs"]
mod child_items_test;

#[cfg(test)]
#[path = "collab_relaunch_test.rs"]
mod collab_relaunch_test;
