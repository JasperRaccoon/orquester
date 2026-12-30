//! Port of apps/daemon/src/workflows/agent/testing/fake-chat-host.ts
//!
//! A faithful in-memory stand-in for the daemon's chat routes, as [`DaemonApi`] sees them: for the agent block's tests, and reusable by
//! the MCP / e2e builders.
//!
//! What it simulates (the parts a workflow drives):
//!   - the catalogue reads `load_agents` makes: /api/registry, /api/agent/providers, /api/agent-accounts;
//!   - POST /api/sessions (a chat tab + thread, `owner` recorded), GET /api/sessions, DELETE;
//!   - the commands: /turn (a new turn, or a steer into the running one), /interrupt (settles the running turn `interrupted`, cancels
//!     pending requests, stops background work), /answer, /approval, /dismiss, /account (refused with 409 COMMAND_REJECTED while anything
//!     is in flight, as the host's `identitySwitchRefusal`, and on demand), every one deduplicated by `commandId` through a receipt map
//!     exactly as the host's receipts do;
//!   - GET …/thread snapshots (head, items, turns, pending requests) and GET …/items/:id;
//!   - `session.updated` on the bus after every change, carrying the summary's chat fields (latestTurn, chatSessionStatus, pending flags,
//!     the actionable plan, backgroundLiveness).
//!
//! Provider behaviour is scripted per turn (`behaviour`): a list of steps: reply, ask, ask for an approval, hit a usage limit (failed
//! turn, parked Claude warning, at start), fail auth, fail, propose a plan, start background work (which can hit a limit, or wake the
//! parent into a provider-started turn), or hang. Time is the injected fake clock's; nothing here sleeps.
//!
//! In this port the fields TS assigns (`host.agents = …`) are `RefCell`s and `Cell`s, and a session is a shared [`FakeSession`]: never
//! hold a borrow of one across an await or a call into the host.
use super::super::families::account_family_of;
use super::fake_clock::FakeClock;
use async_trait::async_trait;
use indexmap::IndexMap;
use orq_api_5::api_pkg::{
    AgentAccount, AgentAccountDefaults, AgentChatSessionSummaryFields, BackgroundLiveness, EventMessage, HtmlRenderReference, RegistryKind,
    SYSTEM_ACCOUNT_ID, SessionActivity, SessionActivityState, SessionOwner, SessionStatus, SessionSummary,
};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    AccountHomeKind, AgentAdapterId, AgentChatGoalSummary, ChatBusySwitchState, IDENTITY_CHANGED_ACTIVITY_KIND, LatestTurnSummary, ModelSelection, PendingApproval, PendingRequests, PendingUserInput,
    ProviderOptionSelection, ProviderRequestKind, RuntimeMode, ThreadActivityItem, ThreadActivityTone, ThreadHead, ThreadItem,
    ThreadMessageItem, ThreadMessageKind, ThreadMessageRole, ThreadSessionState, ThreadSessionStatus, ThreadSnapshotPayload, Turn, TurnState,
    UserInputQuestion, UserInputResponseMode, is_plan_implementation_message,
};
use orq_contracts_1::mcp::daemon_api_contract::{
    DaemonApi, DaemonEventListener, DaemonMethod, DaemonOutcome, DaemonRefusal, DaemonRequestOptions, DaemonResponse, HtmlPreview,
    HtmlPreviewRequest, HtmlRenderPublishRequest, UploadAttachmentMeta, UploadAttachmentResponse,
};
use rt::events::Subscription;
use rt::stream::Readable;
use rt::{Deferred, ErrorClass, LocalBoxFuture, Result, json, str16, uri};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};
use std::sync::LazyLock;

type Map = serde_json::Map<String, Value>;

// Catalogue

rt::string_enum! {
    /// [`FakeModelOption::type`](FakeModelOption).
    #[derive(Default)]
    pub enum FakeModelOptionType { #[default] Select = "select", Boolean = "boolean" }
}

/// One choice of a `select` option.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct FakeModelOptionChoice {
    pub id: String,
    pub label: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub is_default: Option<bool>,
}

/// A model's option, as the providers' catalogue describes it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct FakeModelOption {
    pub id: String,
    pub label: String,
    pub r#type: FakeModelOptionType,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub options: Option<Vec<FakeModelOptionChoice>>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FakeModel {
    pub slug: String,
    pub name: String,
    pub is_default: bool,
    pub options: Option<Vec<FakeModelOption>>,
    /// The catalogue's context window, in tokens.
    pub context_window: Option<i64>,
}
impl FakeModel {
    /// A model with no options. The base for `FakeModel { is_default: true, ..FakeModel::new("opus", "Opus") }`.
    pub fn new(slug: impl Into<String>, name: impl Into<String>) -> Self {
        Self { slug: slug.into(), name: name.into(), ..Self::default() }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FakeAgent {
    /// Registry refId.
    pub id: String,
    pub name: String,
    pub adapter: AgentAdapterId,
    /// TS's `enabled !== false`.
    pub enabled: bool,
    pub models: Vec<FakeModel>,
}
impl FakeAgent {
    /// An enabled agent.
    pub fn new(id: impl Into<String>, name: impl Into<String>, adapter: AgentAdapterId, models: Vec<FakeModel>) -> Self {
        Self { id: id.into(), name: name.into(), adapter, enabled: true, models }
    }
}

/// Claude, Codex, Grok and OpenCode, each with its models.
pub static DEFAULT_FAKE_AGENTS: LazyLock<Vec<FakeAgent>> = LazyLock::new(|| {
    let choice = |id: &str, label: &str, is_default| FakeModelOptionChoice { id: id.into(), label: label.into(), is_default };
    let effort = FakeModelOption {
        id: "effort".into(),
        label: "Effort".into(),
        r#type: FakeModelOptionType::Select,
        options: Some(vec![choice("low", "Low", None), choice("high", "High", Some(true))]),
    };
    let model = |slug: &str, name: &str, is_default, options: Option<&FakeModelOption>| FakeModel {
        is_default,
        options: options.map(|option| vec![option.clone()]),
        ..FakeModel::new(slug, name)
    };
    vec![
        FakeAgent::new(
            "claude",
            "Claude Code",
            AgentAdapterId::Claude,
            vec![model("opus", "Opus", true, Some(&effort)), model("sonnet", "Sonnet", false, Some(&effort))],
        ),
        FakeAgent::new("codex", "Codex", AgentAdapterId::Codex, vec![model("gpt-5", "GPT-5", true, Some(&effort))]),
        FakeAgent::new("grok", "Grok", AgentAdapterId::Grok, vec![model("grok-4", "Grok 4", true, None)]),
        FakeAgent::new("opencode", "OpenCode", AgentAdapterId::Opencode, vec![model("oc/model", "OC Model", true, None)]),
    ]
});

// Scripted provider behaviour

/// [`ProviderStep::Limit`]. Default: a `runtime.error {reason:"usage_limit"}` and the turn settles `failed`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LimitStep {
    pub resets_at: Option<String>,
    /// A Claude-style `runtime.warning`, and the turn stays running until interrupted.
    pub parked: bool,
    /// The provider never starts: the turn fails with no turn id and the session reads `error`.
    pub at_start: bool,
    pub message: Option<String>,
}

/// [`ProviderStep::Background`].
#[derive(Clone, Default)]
pub struct BackgroundStep {
    /// Default: `Working`.
    pub liveness: Option<BackgroundLiveness>,
    pub steps: Vec<ProviderStep>,
    pub forever: bool,
}

/// [`ProviderStep::Call`]'s callback; it gets the session id.
pub type ProviderCall = Rc<dyn Fn(&str) -> LocalBoxFuture<'static, Result<()>>>;

/// One thing a scripted provider does.
#[derive(Clone)]
pub enum ProviderStep {
    Wait {
        ms: i64,
    },
    /// An assistant message (the parent's unless `agent_id`).
    Say {
        text: String,
        message_kind: Option<ThreadMessageKind>,
        agent_id: Option<String>,
    },
    /// A structured question; the step blocks until it is answered (or the turn is interrupted).
    Ask {
        questions: Vec<UserInputQuestion>,
        response_mode: Option<UserInputResponseMode>,
    },
    /// A tool approval; blocks until decided.
    Approval {
        detail: Option<String>,
    },
    /// A usage limit.
    Limit(LimitStep),
    /// The login was refused: `runtime.error {reason:"auth"}`, turn failed, session `error`.
    Auth {
        message: Option<String>,
    },
    /// An ordinary failure with no reason: turn failed, session `error` with `lastError`.
    Fail {
        message: String,
    },
    /// A proposed plan (the model called ExitPlanMode anyway); the turn completes with it actionable.
    Plan {
        markdown: String,
    },
    /// Background work that outlives the turn: liveness set while its steps run, cleared after.
    Background(BackgroundStep),
    /// Inside background work: it ends and wakes the parent into a turn of the provider's own, after `delay_ms` with the thread idle
    /// meanwhile (a Claude wake still held), else at once.
    Wake {
        steps: Vec<ProviderStep>,
        delay_ms: Option<i64>,
    },
    /// Never finishes on its own.
    Hang,
    /// A tool call the agent makes mid-turn (e.g. report_step_result), simulated by the callback; awaited.
    Call(ProviderCall),
}
impl ProviderStep {
    /// `{ kind: "say", text }`.
    pub fn say(text: impl Into<String>) -> Self {
        Self::Say { text: text.into(), message_kind: None, agent_id: None }
    }
    /// `{ kind: "limit" }`, naming no reset.
    pub fn limit() -> Self {
        Self::Limit(LimitStep::default())
    }
    /// `{ kind: "limit", resetsAt }`.
    pub fn limit_until(resets_at: impl Into<String>) -> Self {
        Self::Limit(LimitStep { resets_at: Some(resets_at.into()), ..LimitStep::default() })
    }
    /// `{ kind: "call", fn }`.
    pub fn call(f: impl Fn(&str) -> LocalBoxFuture<'static, Result<()>> + 'static) -> Self {
        Self::Call(Rc::new(f))
    }
}

/// A turn the provider runs.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FakeTurnInfo {
    pub session_id: String,
    pub ref_id: String,
    pub model: String,
    /// "system" for the daemon user's own login.
    pub account_id: String,
    pub input: String,
    /// 1-based, per session.
    pub turn_number: usize,
    pub provider_started: bool,
}

/// What the provider does on a turn.
pub type FakeBehaviour = Rc<dyn Fn(&FakeTurnInfo) -> Vec<ProviderStep>>;

// State

/// What a blocked step ends with when its session stops.
struct Stopped;
impl ErrorClass for Stopped {
    fn name(&self) -> Cow<'static, str> {
        "Error".into()
    }
    fn message(&self) -> String {
        String::new()
    }
}

/// A command's answer, kept for its `commandId`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct FakeReceipt {
    pub seq: i64,
}

/// A command a session received.
#[derive(Clone, Debug, PartialEq)]
pub struct FakeCommand {
    pub name: String,
    pub body: Map,
    pub deduped: bool,
}

pub struct FakeSessionState {
    pub id: String,
    pub ref_id: String,
    pub adapter: AgentAdapterId,
    pub title: String,
    pub project_path: String,
    pub cwd: String,
    pub account_id: String,
    pub model: String,
    pub options: Vec<ProviderOptionSelection>,
    pub runtime_mode: RuntimeMode,
    pub profile_id: Option<String>,
    pub owner: Option<SessionOwner>,
    pub created_at: String,
    pub order: i64,
    pub status: ThreadSessionStatus,
    pub active_turn_id: Option<String>,
    pub last_error: Option<String>,
    pub items: Vec<ThreadItem>,
    pub turns: Vec<Turn>,
    pub approvals: Vec<PendingApproval>,
    pub user_inputs: Vec<PendingUserInput>,
    pub background_liveness: Option<BackgroundLiveness>,
    pub background_count: i64,
    /// A busy account switch in flight, and the chat's goal: a test sets them.
    pub account_switch: Option<ChatBusySwitchState>,
    pub goal: Option<AgentChatGoalSummary>,
    pub receipts: IndexMap<String, FakeReceipt>,
    pub seq: i64,
    /// Bumped by every interrupt: running step loops of an older epoch stop.
    pub epoch: i64,
    pub closed: bool,
    /// The steps blocked on a request, by request id: resolved with the answer, rejected when the session stops.
    waiters: IndexMap<String, Deferred<Result<Value>>>,
    /// The request body of every command this session received, in order (duplicates included).
    pub commands: Vec<FakeCommand>,
}

/// A session of the host, shared with it.
pub type FakeSession = Rc<RefCell<FakeSessionState>>;

/// What [`FakeChatHost::new`] takes.
#[derive(Clone)]
pub struct FakeChatHostOptions {
    pub clock: Rc<FakeClock>,
    /// Default: [`DEFAULT_FAKE_AGENTS`].
    pub agents: Option<Vec<FakeAgent>>,
    pub accounts: Option<Vec<AgentAccount>>,
    /// Default: every turn says "Done.".
    pub behaviour: Option<FakeBehaviour>,
}
impl FakeChatHostOptions {
    /// Every default. The base for `FakeChatHostOptions { accounts: …, ..FakeChatHostOptions::new(clock) }`.
    pub fn new(clock: Rc<FakeClock>) -> Self {
        Self { clock, agents: None, accounts: None, behaviour: None }
    }
}

/// A request the host got.
#[derive(Clone, Debug, PartialEq)]
pub struct FakeCall {
    pub method: DaemonMethod,
    pub path: String,
    pub body: Option<Value>,
}

/// [`FakeChatHost::profile_refusal`]'s check: `(profile_id, ref_id)`.
pub type ProfileRefusal = Rc<dyn Fn(&str, &str) -> Option<DaemonRefusal>>;

/// The fake host. Shared as `Rc<FakeChatHost>`, which is an `Rc<dyn DaemonApi>` too.
pub struct FakeChatHost {
    /// Itself, for the turns it runs in the background.
    me: Weak<FakeChatHost>,
    pub fs_root: String,
    pub workspaces_dir: String,
    pub clock: Rc<FakeClock>,
    pub agents: RefCell<Vec<FakeAgent>>,
    pub accounts: RefCell<Vec<AgentAccount>>,
    pub defaults: RefCell<AgentAccountDefaults>,
    pub behaviour: RefCell<FakeBehaviour>,
    /// By id, in creation order; closed ones stay.
    pub sessions: RefCell<IndexMap<String, FakeSession>>,
    /// Every turn the provider ran, in order.
    pub turn_log: RefCell<Vec<FakeTurnInfo>>,
    /// Every request, in order.
    pub calls: RefCell<Vec<FakeCall>>,
    /// Account switches still to refuse (409), whatever the session's state.
    pub refuse_account_switches: Cell<i64>,
    /// Session creates still to refuse with 503 HOST_UNAVAILABLE.
    pub unavailable_creates: Cell<i64>,
    /// The daemon's answer to a create naming an Agent Profile: a refusal (400 `{code, message}`), or `None` to launch.
    pub profile_refusal: RefCell<Option<ProfileRefusal>>,
    /// By subscription number, in order.
    listeners: Rc<RefCell<IndexMap<u64, DaemonEventListener>>>,
    next_listener: Cell<u64>,
    next_session: Cell<i64>,
    next_item: Cell<i64>,
    next_turn: Cell<i64>,
    next_request: Cell<i64>,
    next_event: Cell<i64>,
}

impl FakeChatHost {
    pub fn new(opts: FakeChatHostOptions) -> Rc<Self> {
        Rc::new_cyclic(|me| Self {
            me: me.clone(),
            fs_root: "/w".into(),
            workspaces_dir: "/w".into(),
            clock: opts.clock,
            agents: RefCell::new(opts.agents.unwrap_or_else(|| DEFAULT_FAKE_AGENTS.clone())),
            accounts: RefCell::new(opts.accounts.unwrap_or_default()),
            defaults: RefCell::default(),
            behaviour: RefCell::new(opts.behaviour.unwrap_or_else(|| Rc::new(|_| vec![ProviderStep::say("Done.")]))),
            sessions: RefCell::default(),
            turn_log: RefCell::default(),
            calls: RefCell::default(),
            refuse_account_switches: Cell::new(0),
            unavailable_creates: Cell::new(0),
            profile_refusal: RefCell::new(None),
            listeners: Rc::default(),
            next_listener: Cell::new(0),
            next_session: Cell::new(0),
            next_item: Cell::new(0),
            next_turn: Cell::new(0),
            next_request: Cell::new(0),
            next_event: Cell::new(0),
        })
    }

    /// `host.behaviour = turn => …`.
    pub fn set_behaviour(&self, behaviour: impl Fn(&FakeTurnInfo) -> Vec<ProviderStep> + 'static) {
        *self.behaviour.borrow_mut() = Rc::new(behaviour);
    }

    /// The session by that id. Panics (TS throws) when there is none.
    pub fn session(&self, id: &str) -> FakeSession {
        self.sessions.borrow().get(id).cloned().unwrap_or_else(|| panic!("no fake session {id}"))
    }

    /// The sessions a workflow block owns, in creation order.
    pub fn sessions_owned_by(&self, node_id: &str) -> Vec<FakeSession> {
        let owned = |s: &&FakeSession| matches!(&s.borrow().owner, Some(SessionOwner::Workflow(owner)) if owner.node_id == node_id);
        self.sessions.borrow().values().filter(owned).cloned().collect()
    }

    /// How many commands of that name the sessions took, duplicates left out.
    pub fn command_count(&self, name: &str) -> usize {
        let count = |s: &FakeSession| s.borrow().commands.iter().filter(|command| command.name == name && !command.deduped).count();
        self.sessions.borrow().values().map(count).sum()
    }

    // Internals

    fn now(&self) -> String {
        use orq_workflows_1::workflows::contracts::Clock;
        self.clock.now().to_iso_string().unwrap_or_default()
    }

    fn registry(&self) -> Value {
        let agents = self.agents.borrow();
        let agents = agents.iter().map(|a| {
            json!({
                "id": a.id,
                "name": a.name,
                "kind": "agent",
                "bin": [a.id],
                "enabled": a.enabled,
                "resolvedBin": format!("/bin/{}", a.id),
                "chat": { "adapter": a.adapter },
            })
        });
        json!({ "shells": [], "agents": agents.collect::<Vec<_>>(), "ides": [], "fileExplorers": [], "browsers": [] })
    }

    fn providers(&self) -> Value {
        let agents = self.agents.borrow();
        let mut by_adapter: IndexMap<AgentAdapterId, &FakeAgent> = IndexMap::new();
        for a in agents.iter() {
            by_adapter.entry(a.adapter).or_insert(a);
        }
        let model = |m: &FakeModel| {
            let mut out = Map::new();
            out.insert("slug".into(), json!(m.slug));
            out.insert("name".into(), json!(m.name));
            if m.is_default {
                out.insert("isDefault".into(), json!(true));
            }
            if let Some(context_window) = m.context_window {
                out.insert("contextWindow".into(), json!(context_window));
            }
            out.insert("capabilities".into(), json!({ "optionDescriptors": m.options.as_deref().unwrap_or_default() }));
            out
        };
        let providers = by_adapter.iter().map(|(adapter, a)| {
            json!({
                "id": adapter,
                "installed": true,
                "version": "1.0.0",
                "status": "ready",
                "auth": { "status": "authenticated" },
                "models": a.models.iter().map(model).collect::<Vec<_>>(),
                "capabilities": {},
            })
        });
        json!({ "providers": providers.collect::<Vec<_>>() })
    }

    /// Whether that account may run that agent.
    fn account_runs(&self, account_id: &str, ref_id: &str) -> bool {
        let family = account_family_of(ref_id);
        self.accounts.borrow().iter().find(|account| account.id == account_id).is_some_and(|account| Some(account.agent) == family)
    }

    /// `request`, but for the turn of the event loop its answer takes.
    fn route(&self, method: DaemonMethod, path: &str, opts: DaemonRequestOptions) -> Result<DaemonResponse> {
        self.calls.borrow_mut().push(FakeCall { method, path: path.to_owned(), body: opts.body.clone() });
        let body = match opts.body {
            Some(Value::Object(body)) => body,
            _ => Map::new(),
        };
        match (method, path) {
            (DaemonMethod::Get, "/api/registry") => return Ok(ok(self.registry())),
            (DaemonMethod::Get, "/api/agent/providers") => return Ok(ok(self.providers())),
            (DaemonMethod::Get, "/api/agent-accounts") => {
                return Ok(ok(json!({ "accounts": &*self.accounts.borrow(), "defaults": &*self.defaults.borrow() })));
            }
            (DaemonMethod::Get, "/api/sessions") => {
                let project_path = opts.query.as_ref().and_then(|query| query.get("projectPath")).filter(|path| !path.is_empty());
                let sessions = self.sessions.borrow();
                let open = sessions.values().map(|s| s.borrow()).filter(|s| !s.closed && project_path.is_none_or(|path| s.project_path == *path));
                return Ok(ok(open.map(|s| json::to_value(&self.summary(&s))).collect()));
            }
            (DaemonMethod::Post, "/api/sessions") => return Ok(self.create(&body)),
            _ => {}
        }
        let no_route = || fail(404, "NOT_FOUND", &format!("no fake route for {method} {path}"));
        let Some(rest) = path.strip_prefix("/api/sessions/") else { return Ok(no_route()) };
        let (id, rest) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
        if id.is_empty() {
            return Ok(no_route());
        }
        let found = self.sessions.borrow().get(&uri::decode_uri_component(id)?).cloned();
        let Some(s) = found.filter(|s| !s.borrow().closed) else {
            return Ok(fail(404, "THREAD_NOT_FOUND", "No chat session with that id."));
        };
        match method {
            DaemonMethod::Delete if rest.is_empty() => return Ok(self.close(&s)),
            DaemonMethod::Get if rest == "/thread" => {
                return Ok(ok(json!({ "kind": "snapshot", "thread": json::to_value(&self.snapshot(&s.borrow())) })));
            }
            DaemonMethod::Get => {
                if let Some(item_id) = rest.strip_prefix("/items/").filter(|id| !id.is_empty()) {
                    let item_id = uri::decode_uri_component(item_id)?;
                    let s = s.borrow();
                    return Ok(match s.items.iter().find(|item| item.id() == item_id) {
                        Some(item) => ok(json!({ "item": json::to_value(item) })),
                        None => fail(404, "ITEM_NOT_FOUND", "No such item."),
                    });
                }
            }
            DaemonMethod::Post => {
                let name = rest.strip_prefix('/').unwrap_or_default();
                if ["turn", "interrupt", "answer", "approval", "dismiss", "account"].contains(&name) {
                    return Ok(self.command(&s, name, body));
                }
            }
            _ => {}
        }
        Ok(no_route())
    }

    fn create(&self, body: &Map) -> DaemonResponse {
        if self.unavailable_creates.get() > 0 {
            self.unavailable_creates.set(self.unavailable_creates.get() - 1);
            return fail(503, "HOST_UNAVAILABLE", "The agent host is restarting.");
        }
        if body.get("kind").and_then(Value::as_str) != Some("agent-chat") {
            return fail(400, "INVALID_ARGUMENT", "only agent-chat sessions are simulated");
        }
        let ref_id = text(body, "refId");
        let agent = self.agents.borrow().iter().find(|a| a.id == ref_id).filter(|a| a.enabled).cloned();
        let Some(agent) = agent else {
            return fail(400, "INVALID_ARGUMENT", &format!("Registry entry \"{ref_id}\" is not available."));
        };
        if let Some(profile_id) = body.get("profileId").and_then(Value::as_str) {
            let check = self.profile_refusal.borrow().clone();
            if let Some(refused) = check.and_then(|check| check(profile_id, &ref_id)) {
                return fail(400, &refused.code, &refused.message);
            }
        }
        let chat = body.get("chat").unwrap_or(&Value::Null);
        let mut account_id = json::non_empty(body.get("accountId").and_then(Value::as_str)).unwrap_or(SYSTEM_ACCOUNT_ID);
        // The daemon's silent degrade: a wrong-family id launches the system login.
        if account_id != SYSTEM_ACCOUNT_ID && !self.account_runs(account_id, &ref_id) {
            account_id = SYSTEM_ACCOUNT_ID;
        }
        let order = bump(&self.next_session);
        let id = format!("s{order}");
        let present = |key: &str| body.get(key).filter(|value| !value.is_null()).map(json::string);
        let project_path = text(body, "projectPath");
        let session = FakeSessionState {
            id: id.clone(),
            adapter: agent.adapter,
            title: present("title").unwrap_or(agent.name),
            cwd: present("cwd").unwrap_or_else(|| project_path.clone()),
            project_path,
            account_id: account_id.to_owned(),
            model: match json::get_str(chat, &["modelSelection", "model"]) {
                Some(model) => model.to_owned(),
                None => agent.models.first().map(|model| model.slug.clone()).unwrap_or_default(),
            },
            options: json::get(chat, &["modelSelection", "options"]).and_then(|options| json::from_ref(options).ok()).unwrap_or_default(),
            runtime_mode: json::get_str(chat, &["runtimeMode"]).and_then(RuntimeMode::from_name).unwrap_or(RuntimeMode::ApprovalRequired),
            profile_id: body.get("profileId").and_then(Value::as_str).map(str::to_owned),
            owner: body.get("owner").and_then(|owner| json::from_ref(owner).ok()),
            ref_id,
            created_at: self.now(),
            order,
            status: ThreadSessionStatus::Idle,
            active_turn_id: None,
            last_error: None,
            items: Vec::new(),
            turns: Vec::new(),
            approvals: Vec::new(),
            user_inputs: Vec::new(),
            background_liveness: None,
            background_count: 0,
            account_switch: None,
            goal: None,
            receipts: IndexMap::new(),
            seq: 0,
            epoch: 0,
            closed: false,
            waiters: IndexMap::new(),
            commands: Vec::new(),
        };
        let summary = json::to_value(&self.summary(&session));
        self.sessions.borrow_mut().insert(id, Rc::new(RefCell::new(session)));
        self.emit("session.created", summary.clone());
        ok(summary)
    }

    fn close(&self, s: &FakeSession) -> DaemonResponse {
        let id = {
            let mut s = s.borrow_mut();
            s.closed = true;
            s.epoch += 1;
            stop_waiters(&mut s);
            s.id.clone()
        };
        self.emit("session.closed", json!({ "id": id }));
        ok(json!({ "ok": true }))
    }

    fn command(&self, s: &FakeSession, name: &str, body: Map) -> DaemonResponse {
        let command_id = body.get("commandId").and_then(Value::as_str).unwrap_or_default().to_owned();
        if command_id.is_empty() {
            return fail(400, "INVALID_COMMAND", "commandId is required.");
        }
        let receipt = s.borrow().receipts.get(&command_id).copied();
        s.borrow_mut().commands.push(FakeCommand { name: name.to_owned(), body: body.clone(), deduped: receipt.is_some() });
        if let Some(receipt) = receipt {
            return ok(json!(receipt));
        }
        let result = self.apply(s, name, &body);
        if result.status >= 400 {
            return result;
        }
        let receipt = {
            let mut s = s.borrow_mut();
            s.seq += 1;
            let receipt = FakeReceipt { seq: s.seq };
            s.receipts.insert(command_id, receipt);
            receipt
        };
        self.publish(s);
        ok(json!(receipt))
    }

    fn apply(&self, s: &FakeSession, name: &str, body: &Map) -> DaemonResponse {
        let done = || ok(json!({}));
        match name {
            "turn" => {
                let input = text(body, "input");
                if str16::trim(&input).is_empty() {
                    return fail(400, "INVALID_COMMAND", "input is required.");
                }
                let running = s.borrow().turns.last().filter(|turn| is_open(turn)).map(|turn| turn.turn_id.clone());
                match running {
                    // A steer: the message joins the running turn.
                    Some(turn_id) => self.push_message(s, ThreadMessageRole::User, &input, turn_id, None, None),
                    None => self.start_turn(s, &input, false, None),
                }
                done()
            }
            "interrupt" => {
                self.interrupt(s);
                done()
            }
            "answer" => {
                let request_id = text(body, "requestId");
                let request = {
                    let mut s = s.borrow_mut();
                    let at = s.user_inputs.iter().position(|r| r.request_id == request_id);
                    at.map(|at| s.user_inputs.remove(at))
                };
                let Some(request) = request else { return fail(409, "COMMAND_REJECTED", "That request is no longer pending.") };
                let answers = body.get("answers");
                let mut payload = Map::new();
                payload.insert("requestId".into(), json!(request_id));
                if let Some(answers) = answers {
                    payload.insert("answers".into(), answers.clone());
                }
                let turn_id = request.turn_id.flatten();
                self.push_activity(s, "user-input.resolved", "User input submitted", payload.into(), turn_id, ThreadActivityTone::Info, None);
                resolve_waiter(s, &request_id, answers);
                done()
            }
            "approval" => {
                let request_id = text(body, "requestId");
                let request = {
                    let mut s = s.borrow_mut();
                    let at = s.approvals.iter().position(|r| r.request_id == request_id);
                    at.map(|at| s.approvals.remove(at))
                };
                if request.is_none() {
                    return fail(409, "COMMAND_REJECTED", "That request is no longer pending.");
                }
                let decision = body.get("decision");
                let mut payload = Map::new();
                payload.insert("requestId".into(), json!(request_id));
                if let Some(decision) = decision {
                    payload.insert("decision".into(), decision.clone());
                }
                let turn_id = s.borrow().active_turn_id.clone();
                self.push_activity(s, "approval.resolved", "Approval resolved", payload.into(), turn_id, ThreadActivityTone::Info, None);
                resolve_waiter(s, &request_id, decision);
                done()
            }
            "dismiss" => {
                let request_id = text(body, "requestId");
                s.borrow_mut().user_inputs.retain(|r| r.request_id != request_id);
                resolve_waiter(s, &request_id, None);
                done()
            }
            "account" => {
                let account_id = text(body, "accountId");
                if s.borrow().adapter == AgentAdapterId::Opencode {
                    return fail(400, "INVALID_COMMAND", "OpenCode threads always run under the server's own identity.");
                }
                if account_id != SYSTEM_ACCOUNT_ID && !self.account_runs(&account_id, &s.borrow().ref_id) {
                    return fail(400, "INVALID_COMMAND", "That account cannot run this agent.");
                }
                if self.refuse_account_switches.get() > 0 {
                    self.refuse_account_switches.set(self.refuse_account_switches.get() - 1);
                    return fail(409, "COMMAND_REJECTED", "Wait for the background work to finish before switching accounts.");
                }
                if let Some(refusal) = switch_refusal(&s.borrow()) {
                    return fail(409, "COMMAND_REJECTED", refusal);
                }
                if account_id == s.borrow().account_id {
                    return done();
                }
                let previous = std::mem::replace(&mut s.borrow_mut().account_id, account_id.clone());
                let mut payload = json!({ "accountId": account_id });
                if previous != SYSTEM_ACCOUNT_ID {
                    payload["previousAccountId"] = json!(previous);
                }
                self.push_activity(s, IDENTITY_CHANGED_ACTIVITY_KIND, "Switched account", payload, None, ThreadActivityTone::Info, None);
                done()
            }
            _ => fail(404, "NOT_FOUND", name),
        }
    }

    fn interrupt(&self, s: &FakeSession) {
        let now = self.now();
        let (user_inputs, approvals, active_turn_id) = {
            let mut s = s.borrow_mut();
            s.epoch += 1;
            if let Some(last) = s.turns.last_mut().filter(|turn| is_open(turn)) {
                last.state = TurnState::Interrupted;
                last.completed_at = Some(now);
            }
            (std::mem::take(&mut s.user_inputs), std::mem::take(&mut s.approvals), s.active_turn_id.clone())
        };
        for r in user_inputs {
            let payload = json!({ "requestId": r.request_id, "withdrawn": true });
            self.push_activity(s, "user-input.resolved", "Question cancelled", payload, r.turn_id.flatten(), ThreadActivityTone::Info, None);
        }
        for r in approvals {
            let payload = json!({ "requestId": r.request_id, "decision": "cancel" });
            self.push_activity(s, "approval.resolved", "Request cancelled", payload, active_turn_id.clone(), ThreadActivityTone::Info, None);
        }
        let mut s = s.borrow_mut();
        stop_waiters(&mut s);
        s.background_liveness = None;
        s.background_count = 0;
        s.active_turn_id = None;
        if matches!(s.status, ThreadSessionStatus::Running | ThreadSessionStatus::Starting) {
            s.status = ThreadSessionStatus::Ready;
        }
    }

    fn start_turn(&self, s: &FakeSession, input: &str, provider_started: bool, steps_override: Option<Vec<ProviderStep>>) {
        let now = self.now();
        if !provider_started {
            self.push_message(s, ThreadMessageRole::User, input, None, None, None);
        }
        let info = {
            let s = s.borrow();
            FakeTurnInfo {
                session_id: s.id.clone(),
                ref_id: s.ref_id.clone(),
                model: s.model.clone(),
                account_id: s.account_id.clone(),
                input: input.to_owned(),
                turn_number: s.turns.len() + 1,
                provider_started,
            }
        };
        self.turn_log.borrow_mut().push(info.clone());
        let steps = steps_override.unwrap_or_else(|| {
            let behaviour = self.behaviour.borrow().clone();
            behaviour(&info)
        });
        if let Some(ProviderStep::Limit(first)) = steps.first()
            && first.at_start
        {
            let message = first.message.clone().unwrap_or_else(|| limit_message(&info.ref_id, first));
            s.borrow_mut().turns.push(Turn {
                completed_at: Some(now.clone()),
                error_message: Some(message.clone()),
                ..Turn::new(None, TurnState::Failed, now)
            });
            self.push_activity(s, "runtime.error", &message, limit_payload(&message, first, true), None, ThreadActivityTone::Error, None);
            let mut s = s.borrow_mut();
            s.status = ThreadSessionStatus::Error;
            s.last_error = Some(message);
            return;
        }
        let turn_id = format!("turn-{}", bump(&self.next_turn));
        let epoch = {
            let mut s = s.borrow_mut();
            // The user message joins the turn it opened.
            let last_user = s.items.iter_mut().rev().find_map(|item| match item {
                ThreadItem::Message(message) if message.role == ThreadMessageRole::User => Some(message),
                _ => None,
            });
            let user_message_id = last_user.filter(|_| !provider_started).map(|message| {
                if message.turn_id.is_none() {
                    Rc::make_mut(message).turn_id = Some(turn_id.clone());
                }
                message.id.clone()
            });
            s.turns.push(Turn {
                turn_count: Some(info.turn_number as i64),
                started_at: Some(now.clone()),
                user_message_id,
                ..Turn::new(Some(turn_id.clone()), TurnState::Running, now)
            });
            s.active_turn_id = Some(turn_id.clone());
            s.status = ThreadSessionStatus::Running;
            s.last_error = None;
            s.epoch
        };
        let Some(host) = self.me.upgrade() else { return };
        rt::spawn(host.run_turn(s.clone(), turn_id, steps, epoch)).detach();
    }

    async fn run_turn(self: Rc<Self>, s: FakeSession, turn_id: String, steps: Vec<ProviderStep>, epoch: i64) {
        let outcome = self.run_steps(&s, steps, &turn_id, epoch).await;
        // The turn of the event loop an async call takes at least: whoever started this turn goes first.
        rt::promise::tick().await;
        match outcome {
            Ok(StepsOutcome::Completed) => {}
            Ok(_) => return,
            Err(error) if error.is::<Stopped>() => return,
            Err(error) => return rt::tick::uncaught(&error),
        }
        let now = self.now();
        {
            let mut s = s.borrow_mut();
            if s.epoch != epoch || s.closed {
                return;
            }
            let turn = s.turns.iter_mut().find(|turn| turn.turn_id.as_deref() == Some(turn_id.as_str()));
            let Some(turn) = turn.filter(|turn| turn.state == TurnState::Running) else { return };
            turn.state = TurnState::Completed;
            turn.completed_at = Some(now);
            s.active_turn_id = None;
            s.status = ThreadSessionStatus::Ready;
        }
        self.publish(&s);
    }

    async fn run_steps(&self, s: &FakeSession, steps: Vec<ProviderStep>, turn_id: &str, epoch: i64) -> Result<StepsOutcome> {
        let turn = || Some(turn_id.to_owned());
        for step in steps {
            if is_stale(s, epoch) {
                return Ok(StepsOutcome::Stopped);
            }
            match step {
                ProviderStep::Wait { ms } => self.clock.sleep(ms).await,
                ProviderStep::Say { text, message_kind, agent_id } => {
                    self.push_message(s, ThreadMessageRole::Assistant, &text, turn(), agent_id, message_kind);
                    self.publish(s);
                }
                ProviderStep::Ask { questions, response_mode } => {
                    let request_id = format!("q{}", bump(&self.next_request));
                    let payload = json!({ "requestId": request_id, "questions": json::to_value(&questions) });
                    s.borrow_mut().user_inputs.push(PendingUserInput {
                        request_id: request_id.clone(),
                        created_at: self.now(),
                        questions,
                        response_mode,
                        dismissible: response_mode == Some(UserInputResponseMode::Message),
                        turn_id: Some(turn()),
                        origin: rt::Origin::new(),
                    });
                    self.push_activity(s, "user-input.requested", "Question", payload, turn(), ThreadActivityTone::Info, None);
                    self.publish(s);
                    wait_for(s, request_id).await?;
                }
                ProviderStep::Approval { detail } => {
                    let request_id = format!("a{}", bump(&self.next_request));
                    s.borrow_mut().approvals.push(PendingApproval {
                        request_id: request_id.clone(),
                        request_kind: ProviderRequestKind::Command,
                        created_at: self.now(),
                        detail: detail.filter(|detail| !detail.is_empty()),
                        reason: None,
                        requesting_agent_id: None,
                        app_name: None,
                        tool_use_id: None,
                        options: None,
                        origin: rt::Origin::new(),
                    });
                    let payload = json!({ "requestId": request_id });
                    self.push_activity(s, "approval.requested", "Approval requested", payload, turn(), ThreadActivityTone::Approval, None);
                    self.publish(s);
                    wait_for(s, request_id).await?;
                }
                ProviderStep::Limit(step) => {
                    let message = step.message.clone().unwrap_or_else(|| limit_message(&s.borrow().ref_id, &step));
                    if step.parked {
                        let payload = limit_payload(&message, &step, false);
                        self.push_activity(s, "runtime.warning", &message, payload, turn(), ThreadActivityTone::Info, None);
                        self.publish(s);
                        // Parked until interrupted (the epoch moves; this never resolves).
                        return std::future::pending().await;
                    }
                    let payload = limit_payload(&message, &step, true);
                    self.push_activity(s, "runtime.error", &message, payload, turn(), ThreadActivityTone::Error, None);
                    self.fail_turn(s, turn_id, &message, false);
                    return Ok(StepsOutcome::Failed);
                }
                ProviderStep::Auth { message } => {
                    let message = message.unwrap_or_else(|| "Claude is not logged in. Run /login.".to_owned());
                    let payload = json!({ "message": message, "class": "provider_error", "reason": "auth" });
                    self.push_activity(s, "runtime.error", &message, payload, turn(), ThreadActivityTone::Error, None);
                    self.fail_turn(s, turn_id, &message, true);
                    return Ok(StepsOutcome::Failed);
                }
                ProviderStep::Fail { message } => {
                    let payload = json!({ "message": message, "class": "provider_error" });
                    self.push_activity(s, "runtime.error", &message, payload, turn(), ThreadActivityTone::Error, None);
                    self.fail_turn(s, turn_id, &message, true);
                    return Ok(StepsOutcome::Failed);
                }
                ProviderStep::Plan { markdown } => {
                    let payload = json!({ "planMarkdown": markdown });
                    self.push_activity(s, "turn.proposed.completed", "Proposed plan", payload, turn(), ThreadActivityTone::Info, None);
                    self.publish(s);
                }
                ProviderStep::Background(step) => {
                    if let Some(host) = self.me.upgrade() {
                        rt::spawn(host.run_background(s.clone(), step, epoch)).detach();
                    }
                }
                ProviderStep::Wake { steps, .. } => self.start_turn(s, "", true, Some(steps)),
                ProviderStep::Hang => return std::future::pending().await,
                ProviderStep::Call(f) => {
                    let id = s.borrow().id.clone();
                    f(&id).await?;
                    rt::promise::tick().await;
                }
            }
        }
        Ok(StepsOutcome::Completed)
    }

    async fn run_background(self: Rc<Self>, s: FakeSession, step: BackgroundStep, epoch: i64) {
        {
            let mut s = s.borrow_mut();
            s.background_count += 1;
            s.background_liveness = Some(step.liveness.unwrap_or(BackgroundLiveness::Working));
        }
        self.publish(&s);
        let completed = self.run_background_steps(&s, step.steps, epoch).await;
        rt::promise::tick().await;
        if completed && !step.forever && !is_stale(&s, epoch) {
            self.end_background(&s);
        }
    }

    fn end_background(&self, s: &FakeSession) {
        {
            let mut s = s.borrow_mut();
            s.background_count = (s.background_count - 1).max(0);
            if s.background_count == 0 {
                s.background_liveness = None;
            }
        }
        // The roster's end row, as a real host writes one for a subagent or a background shell.
        let payload = json!({ "taskId": BACKGROUND_AGENT, "status": "completed" });
        self.push_activity(s, "task.completed", "Task completed", payload, None, ThreadActivityTone::Info, Some(BACKGROUND_AGENT));
        self.publish(s);
    }

    /// Background steps: a limit here is an error row with no turn to fail; `wake` ends the work and wakes the parent. True when they ran
    /// to their end; false when they were stopped, or woke the parent.
    async fn run_background_steps(&self, s: &FakeSession, steps: Vec<ProviderStep>, epoch: i64) -> bool {
        for step in steps {
            if is_stale(s, epoch) {
                return false;
            }
            match step {
                ProviderStep::Wait { ms } => self.clock.sleep(ms).await,
                ProviderStep::Say { text, message_kind, agent_id } => {
                    let agent_id = agent_id.unwrap_or_else(|| BACKGROUND_AGENT.to_owned());
                    self.push_message(s, ThreadMessageRole::Assistant, &text, None, Some(agent_id), message_kind);
                    self.publish(s);
                }
                ProviderStep::Limit(step) => {
                    let message = step.message.clone().unwrap_or_else(|| limit_message(&s.borrow().ref_id, &step));
                    let payload = limit_payload(&message, &step, true);
                    self.push_activity(s, "runtime.error", &message, payload, None, ThreadActivityTone::Error, Some(BACKGROUND_AGENT));
                    self.publish(s);
                    // The background agent is stuck until interrupted.
                    return std::future::pending().await;
                }
                ProviderStep::Wake { steps, delay_ms } => {
                    self.end_background(s);
                    if let Some(delay_ms) = delay_ms.filter(|&ms| ms != 0) {
                        self.clock.sleep(delay_ms).await;
                        if is_stale(s, epoch) {
                            return false;
                        }
                    }
                    self.start_turn(s, "", true, Some(steps));
                    self.publish(s);
                    return false;
                }
                ProviderStep::Hang => return std::future::pending().await,
                _ => {}
            }
        }
        !is_stale(s, epoch)
    }

    fn fail_turn(&self, s: &FakeSession, turn_id: &str, message: &str, session_error: bool) {
        let now = self.now();
        {
            let mut s = s.borrow_mut();
            let turn = s.turns.iter_mut().find(|turn| turn.turn_id.as_deref() == Some(turn_id));
            if let Some(turn) = turn.filter(|turn| is_open(turn)) {
                turn.state = TurnState::Failed;
                turn.completed_at = Some(now);
                turn.error_message = Some(message.to_owned());
            }
            s.active_turn_id = None;
            s.status = if session_error { ThreadSessionStatus::Error } else { ThreadSessionStatus::Ready };
            if session_error {
                s.last_error = Some(message.to_owned());
            }
        }
        self.publish(s);
    }

    fn push_message(
        &self,
        s: &FakeSession,
        role: ThreadMessageRole,
        text: &str,
        turn_id: Option<String>,
        agent_id: Option<String>,
        message_kind: Option<ThreadMessageKind>,
    ) {
        let message = ThreadMessageItem {
            turn_id,
            agent_id: agent_id.filter(|id| !id.is_empty()),
            message_kind,
            ..ThreadMessageItem::new(format!("m{}", bump(&self.next_item)), role, text, self.now())
        };
        s.borrow_mut().items.push(message.into());
    }

    #[allow(clippy::too_many_arguments)]
    fn push_activity(
        &self,
        s: &FakeSession,
        activity_kind: &str,
        summary: &str,
        payload: Value,
        turn_id: Option<String>,
        tone: ThreadActivityTone,
        agent_id: Option<&str>,
    ) {
        let activity = ThreadActivityItem {
            summary: summary.to_owned(),
            turn_id,
            agent_id: agent_id.map(str::to_owned),
            ..ThreadActivityItem::new(format!("i{}", bump(&self.next_item)), tone, activity_kind, payload, self.now())
        };
        s.borrow_mut().items.push(activity.into());
    }

    /// The session's tab summary, as the routes and the bus carry it.
    pub fn summary(&self, s: &FakeSessionState) -> SessionSummary {
        SessionSummary {
            id: s.id.clone(),
            kind: RegistryKind::AgentChat,
            ref_id: s.ref_id.clone(),
            account_id: (s.account_id != SYSTEM_ACCOUNT_ID).then(|| s.account_id.clone()),
            title: s.title.clone(),
            project_path: s.project_path.clone(),
            cwd: s.cwd.clone(),
            status: if s.closed { SessionStatus::Exited } else { SessionStatus::Running },
            order: s.order,
            created_at: s.created_at.clone(),
            profile_id: s.profile_id.clone().map(Some),
            owner: s.owner.clone(),
            activity: Some(SessionActivity {
                state: if s.status == ThreadSessionStatus::Running { SessionActivityState::Working } else { SessionActivityState::Idle },
                needs_attention_at: Some(None),
                ..Default::default()
            }),
            chat: AgentChatSessionSummaryFields {
                has_pending_approvals: Some(!s.approvals.is_empty()),
                has_pending_user_input: Some(!s.user_inputs.is_empty()),
                has_actionable_proposed_plan: Some(has_actionable_plan(s)),
                background_liveness: Some(s.background_liveness),
                latest_turn: Some(s.turns.last().map(|last| LatestTurnSummary {
                    turn_id: last.turn_id.clone(),
                    state: last.state,
                    started_at: last.started_at.clone(),
                    completed_at: last.completed_at.clone(),
                    origin: rt::Origin::new(),
                })),
                chat_session_status: Some(s.status),
                goal: Some(s.goal.clone()),
                ..Default::default()
            },
            account_switch: Some(s.account_switch.clone()),
            ..Default::default()
        }
    }

    /// The session's `GET …/thread` snapshot.
    pub fn snapshot(&self, s: &FakeSessionState) -> ThreadSnapshotPayload {
        let system = s.account_id == SYSTEM_ACCOUNT_ID;
        ThreadSnapshotPayload {
            head: ThreadHead {
                id: s.id.clone(),
                project_path: s.project_path.clone(),
                cwd: s.cwd.clone(),
                title: s.title.clone(),
                adapter: s.adapter,
                ref_id: s.ref_id.clone(),
                account_id: if system { String::new() } else { s.account_id.clone() },
                home: if system { AccountHomeKind::System } else { AccountHomeKind::Account },
                model_selection: ModelSelection { instance_id: None, model: s.model.clone(), options: Some(s.options.clone()), origin: rt::Origin::new() },
                runtime_mode: s.runtime_mode,
                session: ThreadSessionState {
                    active_turn_id: s.active_turn_id.clone(),
                    last_error: s.last_error.clone().filter(|error| !error.is_empty()),
                    ..ThreadSessionState::new(s.status)
                },
                turn_count: s.turns.len() as i64,
                seq: s.seq,
                continue_after_restart: None,
                crash_resumed_turn: None,
                pending_wake: None,
                background_work_live: false,
                auto_continues: None,
                resume_goal_after_restart: false,
                goal_held_for_handover: false,
                lineage: None,
                fork_strategy: None,
                profile_id: None,
                box_id: None,
                created_at: s.created_at.clone(),
                updated_at: self.now(),
                origin: rt::Origin::new(),
            },
            items: s.items.clone(),
            turns: s.turns.clone(),
            checkpoints: Vec::new(),
            pending: PendingRequests { approvals: s.approvals.clone(), user_inputs: s.user_inputs.clone(), origin: rt::Origin::new() },
            roster: Vec::new(),
            seq: s.seq,
            history: None,
            goal: None,
            answered_approvals: None,
            answered_questions: None,
            omitted_agent_ids: None,
            origin: rt::Origin::new(),
        }
    }

    fn publish(&self, s: &FakeSession) {
        let summary = {
            let s = s.borrow();
            if s.closed {
                return;
            }
            self.summary(&s)
        };
        self.emit("session.updated", json::to_value(&summary));
    }

    fn emit(&self, r#type: &str, payload: Value) {
        let id = format!("e{}", bump(&self.next_event));
        let event = EventMessage { id, channel: "sessions".into(), r#type: r#type.into(), created_at: self.now(), payload, seq: None };
        let listeners: Vec<DaemonEventListener> = self.listeners.borrow().values().cloned().collect();
        for listener in listeners {
            // The bus drops nothing for a listener that fails.
            let _ = listener(&event);
        }
    }
}

#[async_trait(?Send)]
impl DaemonApi for FakeChatHost {
    async fn request(&self, method: DaemonMethod, path: &str, opts: DaemonRequestOptions) -> Result<DaemonResponse> {
        let answer = self.route(method, path, opts);
        // An answer takes a turn of the event loop, as every `await` in TS: a turn whose steps wait for nothing has settled by then.
        rt::promise::tick().await;
        answer
    }
    /// Always 503: uploads are not simulated.
    async fn upload_attachment(&self, _session_id: &str, _meta: UploadAttachmentMeta, _bytes: Readable) -> Result<UploadAttachmentResponse> {
        Ok(UploadAttachmentResponse { status: 503, value: json!({ "code": "HOST_UNAVAILABLE", "message": "uploads are not simulated" }) })
    }
    fn subscribe(&self, listener: DaemonEventListener) -> Subscription {
        let id = self.next_listener.get();
        self.next_listener.set(id + 1);
        self.listeners.borrow_mut().insert(id, listener);
        let listeners = Rc::downgrade(&self.listeners);
        Subscription::new(move || {
            // Dropped outside the borrow: the listener's own drop may unsubscribe another.
            let removed = listeners.upgrade().and_then(|listeners| listeners.borrow_mut().shift_remove(&id));
            drop(removed);
        })
    }
    /// Always UNAVAILABLE: pages are not simulated.
    async fn publish_html_render(&self, _request: HtmlRenderPublishRequest) -> Result<DaemonOutcome<HtmlRenderReference>> {
        Ok(Err(DaemonRefusal::new("UNAVAILABLE", "pages are not simulated")))
    }
    /// Always UNAVAILABLE: pages are not simulated.
    async fn preview_html_render(&self, _request: HtmlPreviewRequest) -> Result<DaemonOutcome<HtmlPreview>> {
        Ok(Err(DaemonRefusal::new("UNAVAILABLE", "pages are not simulated")))
    }
    fn fs_root(&self) -> String {
        self.fs_root.clone()
    }
    fn workspaces_dir(&self) -> String {
        self.workspaces_dir.clone()
    }
}

/// How a turn's steps ended.
enum StepsOutcome {
    Completed,
    Failed,
    Stopped,
}

/// The agent that background work runs as.
const BACKGROUND_AGENT: &str = "bg-agent";

/// `++this.next…`.
fn bump(counter: &Cell<i64>) -> i64 {
    counter.set(counter.get() + 1);
    counter.get()
}

/// `String(body[key] ?? "")`.
fn text(body: &Map, key: &str) -> String {
    body.get(key).filter(|value| !value.is_null()).map(json::string).unwrap_or_default()
}

fn is_open(turn: &Turn) -> bool {
    matches!(turn.state, TurnState::Running | TurnState::Pending)
}

/// The session was interrupted or closed since `epoch`.
fn is_stale(s: &FakeSession, epoch: i64) -> bool {
    let s = s.borrow();
    s.epoch != epoch || s.closed
}

fn stop_waiters(s: &mut FakeSessionState) {
    for waiter in std::mem::take(&mut s.waiters).into_values() {
        waiter.reject(Stopped.into());
    }
}

fn resolve_waiter(s: &FakeSession, request_id: &str, value: Option<&Value>) {
    let waiter = s.borrow_mut().waiters.shift_remove(request_id);
    if let Some(waiter) = waiter {
        waiter.resolve(Ok(value.cloned().unwrap_or(Value::Null)));
    }
}

/// Until the request is answered; fails with [`Stopped`] when the session stops.
async fn wait_for(s: &FakeSession, request_id: String) -> Result<Value> {
    let waiter = Deferred::new();
    let answered = waiter.promise();
    s.borrow_mut().waiters.insert(request_id, waiter);
    answered.await
}

fn switch_refusal(s: &FakeSessionState) -> Option<&'static str> {
    if s.active_turn_id.is_some()
        || matches!(s.status, ThreadSessionStatus::Running | ThreadSessionStatus::Starting)
        || s.turns.last().is_some_and(is_open)
    {
        return Some("Wait for the agent to finish the current turn before switching accounts.");
    }
    if s.approvals.len() + s.user_inputs.len() > 0 {
        return Some("Answer the agent's open request before switching accounts.");
    }
    if s.background_liveness.is_some() {
        return Some("Wait for the background work to finish before switching accounts.");
    }
    None
}

fn has_actionable_plan(s: &FakeSessionState) -> bool {
    for item in s.items.iter().rev() {
        match item {
            ThreadItem::Message(message) if message.role == ThreadMessageRole::User && is_plan_implementation_message(&message.text) => {
                return false;
            }
            ThreadItem::Activity(activity) if activity.activity_kind == "turn.proposed.completed" => return true,
            _ => {}
        }
    }
    false
}

fn ok(body: Value) -> DaemonResponse {
    DaemonResponse { status: 200, body }
}

fn fail(status: i64, code: &str, message: &str) -> DaemonResponse {
    DaemonResponse { status, body: json!({ "error": { "code": code, "message": message } }) }
}

fn limit_message(ref_id: &str, step: &LimitStep) -> String {
    let who = if ref_id.starts_with("grok") {
        "Grok"
    } else if ref_id.starts_with("codex") {
        "Codex"
    } else if ref_id == "opencode" {
        "OpenCode"
    } else {
        "Claude"
    };
    let resets = json::non_empty(step.resets_at.as_deref()).map_or(String::new(), |at| format!(" Resets at {at}."));
    format!("{who} usage limit reached.{resets}")
}

/// `error`: a `runtime.error`'s payload, else a `runtime.warning`'s.
fn limit_payload(message: &str, step: &LimitStep, error: bool) -> Value {
    let mut payload = Map::new();
    payload.insert("message".into(), json!(message));
    if error {
        payload.insert("class".into(), json!("provider_error"));
    }
    payload.insert("reason".into(), json!("usage_limit"));
    if let Some(resets_at) = json::non_empty(step.resets_at.as_deref()) {
        payload.insert("resetsAt".into(), json!(resets_at));
    }
    payload.into()
}

/// What [`by_account`] does for one key: fixed steps, or steps by turn. `vec![…].into()` makes the first.
#[derive(Clone)]
pub enum AccountSteps {
    Steps(Vec<ProviderStep>),
    By(FakeBehaviour),
}
impl AccountSteps {
    /// Steps by turn.
    pub fn by(f: impl Fn(&FakeTurnInfo) -> Vec<ProviderStep> + 'static) -> Self {
        Self::By(Rc::new(f))
    }
}
impl From<Vec<ProviderStep>> for AccountSteps {
    fn from(steps: Vec<ProviderStep>) -> Self {
        Self::Steps(steps)
    }
}

/// Behaviour helper: pick steps by the account a turn runs on (`"<refId>:<accountId>"`, then the account id, then the refId), else
/// `fallback` (`None`: says "Done.").
pub fn by_account<K: Into<String>>(map: impl IntoIterator<Item = (K, AccountSteps)>, fallback: Option<Vec<ProviderStep>>) -> FakeBehaviour {
    let map: IndexMap<String, AccountSteps> = map.into_iter().map(|(key, steps)| (key.into(), steps)).collect();
    let fallback = fallback.unwrap_or_else(|| vec![ProviderStep::say("Done.")]);
    Rc::new(move |turn| {
        let hit = map.get(&format!("{}:{}", turn.ref_id, turn.account_id)).or_else(|| map.get(&turn.account_id)).or_else(|| map.get(&turn.ref_id));
        match hit {
            None => fallback.clone(),
            Some(AccountSteps::Steps(steps)) => steps.clone(),
            Some(AccountSteps::By(steps)) => steps(turn),
        }
    })
}
