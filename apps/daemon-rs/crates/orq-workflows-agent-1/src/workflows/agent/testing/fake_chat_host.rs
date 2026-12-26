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
use super::fake_clock::FakeClock;
use async_trait::async_trait;
use indexmap::IndexMap;
use orq_api_5::api_pkg::{
    AgentAccount, AgentAccountDefaults, BackgroundLiveness, EventMessage, HtmlRenderReference, SessionOwner, SessionSummary,
};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    AgentAdapterId, PendingApproval, PendingUserInput, ProviderOptionSelection, RuntimeMode, ThreadItem, ThreadMessageKind,
    ThreadSessionStatus, ThreadSnapshotPayload, Turn, UserInputQuestion, UserInputResponseMode,
};
use orq_contracts_1::mcp::daemon_api_contract::{
    DaemonApi, DaemonEventListener, DaemonMethod, DaemonOutcome, DaemonRefusal, DaemonRequestOptions, DaemonResponse, HtmlPreview,
    HtmlPreviewRequest, HtmlRenderPublishRequest, UploadAttachmentMeta, UploadAttachmentResponse,
};
use rt::events::Subscription;
use rt::stream::Readable;
use rt::{Deferred, LocalBoxFuture, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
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
    pub defaults: Option<AgentAccountDefaults>,
    /// Default: every turn says "Done.".
    pub behaviour: Option<FakeBehaviour>,
    /// Default: "/w".
    pub fs_root: Option<String>,
    /// Default: "/w".
    pub workspaces_dir: Option<String>,
}
impl FakeChatHostOptions {
    /// Every default. The base for `FakeChatHostOptions { accounts: …, ..FakeChatHostOptions::new(clock) }`.
    pub fn new(clock: Rc<FakeClock>) -> Self {
        Self { clock, agents: None, accounts: None, defaults: None, behaviour: None, fs_root: None, workspaces_dir: None }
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
            fs_root: opts.fs_root.unwrap_or_else(|| "/w".into()),
            workspaces_dir: opts.workspaces_dir.unwrap_or_else(|| "/w".into()),
            clock: opts.clock,
            agents: RefCell::new(opts.agents.unwrap_or_else(|| DEFAULT_FAKE_AGENTS.clone())),
            accounts: RefCell::new(opts.accounts.unwrap_or_default()),
            defaults: RefCell::new(opts.defaults.unwrap_or_default()),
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
        todo!()
    }

    /// The sessions a workflow block owns, in creation order.
    pub fn sessions_owned_by(&self, node_id: &str) -> Vec<FakeSession> {
        todo!()
    }

    /// How many commands of that name the sessions took, duplicates left out.
    pub fn command_count(&self, name: &str) -> usize {
        todo!()
    }

    /// The session's tab summary, as the routes and the bus carry it.
    pub fn summary(&self, s: &FakeSessionState) -> SessionSummary {
        todo!()
    }

    /// The session's `GET …/thread` snapshot.
    pub fn snapshot(&self, s: &FakeSessionState) -> ThreadSnapshotPayload {
        todo!()
    }
}

#[async_trait(?Send)]
impl DaemonApi for FakeChatHost {
    async fn request(&self, method: DaemonMethod, path: &str, opts: DaemonRequestOptions) -> Result<DaemonResponse> {
        todo!()
    }
    /// Always 503: uploads are not simulated.
    async fn upload_attachment(&self, session_id: &str, meta: UploadAttachmentMeta, bytes: Readable) -> Result<UploadAttachmentResponse> {
        todo!()
    }
    fn subscribe(&self, listener: DaemonEventListener) -> Subscription {
        todo!()
    }
    /// Always UNAVAILABLE: pages are not simulated.
    async fn publish_html_render(&self, request: HtmlRenderPublishRequest) -> Result<DaemonOutcome<HtmlRenderReference>> {
        todo!()
    }
    /// Always UNAVAILABLE: pages are not simulated.
    async fn preview_html_render(&self, request: HtmlPreviewRequest) -> Result<DaemonOutcome<HtmlPreview>> {
        todo!()
    }
    fn fs_root(&self) -> String {
        self.fs_root.clone()
    }
    fn workspaces_dir(&self) -> String {
        self.workspaces_dir.clone()
    }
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
    todo!()
}
