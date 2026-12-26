//! Port of apps/daemon/src/agent-host/adapters/codex/normalise.ts
//!
//! Codex adapter: `codex app-server` notification → `RuntimeEvent` (spec §4.2, §4.5 Codex "Notifications").
//!
//! Ported from T3 Code (MIT): `apps/server/src/provider/Layers/CodexAdapter.ts:1304-2223`.
//!
//! The match over `ServerNotificationMethod` is **exhaustive** (§4.2): a protocol release that adds a notification is a compile error here,
//! and at run time a method this build has never heard of emits `runtime.warning` rather than being dropped by a catch-all (§10). A warning
//! never ends an active turn.
//!
//! Everything in this module is pure over its own state, so `raw.ndjson` can be replayed straight back through it in a test (§9).
use orq_adapter_codex_3::agent_host::adapters::codex::generated::protocol::v2::CodexErrorInfo;
use orq_adapter_codex_3::agent_host::adapters::codex::goal::CodexGoalTracker;
use orq_adapter_codex_3::agent_host::adapters::codex::usage::CodexUsageTracker;
use indexmap::{IndexMap, IndexSet};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    CanonicalItemType, CanonicalRequestType, GoalUpdatedPayload, ProviderRefs, RuntimeEvent, RuntimeEventBase, RuntimeEventBody,
    RuntimeEventRaw, RuntimeEventRawSource, RuntimeEventType, RuntimeItemStatus,
};
use rt::Result;
use serde::Serialize;
use serde_json::Value;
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
    resets_at: Option<i64>,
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
    last_turn_error_info: RefCell<Option<CodexErrorInfo>>,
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
        todo!()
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
        todo!()
    }

    /// Translate one server notification: its method as it came (one this build does not know included) and its `params` (`null` when the
    /// frame has none).
    ///
    /// Empty for a notification that is deliberately not represented in the §4.2 union; those are listed explicitly in the match, never
    /// reached by a default arm. Fails where TS would throw on a malformed frame, which the peer reports as an unknown one.
    pub fn notification(&self, method: &str, params: &Value) -> Result<Vec<RuntimeEventDraft>> {
        todo!()
    }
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

/// The unknown-method error enumerates the entire ~8 KB client-request catalogue; never log or surface one verbatim (fixtures README
/// observation 13).
const MAX_ERROR_CHARS: usize = 600;

/// Codex's error `message` is frequently a **JSON string**, not prose (fixtures README observation 13), so it needs a second parse before it is
/// presentable, and it may not be JSON at all.
pub fn presentable_error(message: &str) -> String {
    todo!()
}
