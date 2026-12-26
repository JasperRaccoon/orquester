//! Port of apps/daemon/src/mcp/testing/scenario-world.ts
//!
//! The scenario world (unified MCP design 2026-10-15 §14.2.11): the daemon's REAL routes and services wired the way the daemon wires them, on two
//! in-process Fastify apps (the unix-socket one, `local`: the chat transport, the manifest and reply-subscription routes; and the remote HTTP one,
//! `remote`: the external `/mcp`, the GUI's routes, socket-trusted fields stripped), over a FAKE agent host: chat tabs, threads, turns and provider
//! snapshots held in memory and served on the same paths the daemon's chat proxy serves them.
//!
//! Real: the principal hook and nonces; the session-tool call route (THE executor, the catalog); the external `/mcp` server; the approval cards, grants
//! and agent-tools store; the lineage gate on `POST /api/sessions`, the delivery queue and the reply router with its socket-only routes; the
//! saved-prompt store and routes; the workflow store, routes, engine and run store; the Agent Profiles store, service and routes; the agent-profile
//! service, its Claude adapter and routes; the daemon-pointing detector and its route; the chat-manifest refresher and its route; the token-usage
//! scanner over a temp home. Faked: the agent host (tabs, threads, turns, providers), the workspace/account listings and the quota snapshot.
//!
//! Nothing listens on a port and no provider CLI runs. Waits are receipts, bus events and drains, never sleeps. A person answers a card as the GUI
//! does: `POST` on the card route of the remote app, no principal.
use fastify::{Fastify, Inject};
use indexmap::IndexMap;
use mcp_sdk::types::CallToolResult;
use orq_agent_chat_1::agent_chat::lineage::{LineageService, LineageSessions};
use orq_agent_chat_6::agent_chat::replies::ReplyRouter;
use orq_agent_profile_2::agent_profile::service::AgentProfileService;
use orq_agent_profile_infra_1::agent_profile::adapters::types::AgentHomes;
use orq_api_5::api_pkg::{AgentAccountsResponse, EventMessage, SessionOwner, SessionSummary, UsageResponse};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    ProviderModel, RuntimeMode, ThreadHistoryBounds, ThreadItem, ThreadLineage, ThreadSnapshotPayload, ToolApprovalAnswer,
    ToolApprovalAnswerResponse, ToolApprovalSummary, Turn, TurnState, TurnTokenUsage,
};
use orq_auth_1::agent_tools::approval_port::AgentToolsRuntime;
use orq_auth_1::session_tools::session_tools_refresh::SessionToolsRefresher;
use orq_mcp_6::mcp::daemon_api::InjectDaemonApi;
use orq_root_2::usage_tokens::UsageTokensScanner;
use orq_root_3::saved_prompts::SavedPromptsService;
use orq_session_profiles_3::session_profiles::service::SessionProfileService;
use orq_workflows_2::workflows::run_store::FileRunStore;
use orq_workflows_2::workflows::secrets::WorkflowSecretsService;
use orq_workflows_2::workflows::service::WorkflowService;
use orq_workflows_2::workflows::state_store::WorkflowStateStore;
use orq_workflows_4::workflows::daemon_wiring::WorkflowDaemon;
use rt::promise::Deferred;
use rt::{LocalBoxFuture, Promise, Result};
use serde::Serialize;
use serde_json::{Map, Value, json};
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::Rc;

/// The agent host's own bearer on the session-tool routes (the 0600 `agent-host.token`).
pub const HOST_BEARER: &str = "Bearer scenario-host-token";
/// The daemon's own HTTP bearer: what a daemon-pointing user MCP server would carry.
pub const DAEMON_BEARER: &str = "c2NlbmFyaW86JDJhJDEyJHNjZW5hcmlvLWhhc2g=";
/// The daemon's HTTP port as the detector compares URLs (nothing listens on it).
pub const DAEMON_PORT: i64 = 47_123;

// The fake agent host

rt::string_enum! {
    /// The agents the fake host serves.
    pub enum ScenarioAgent { Claude = "claude", Codex = "codex", Grok = "grok", Opencode = "opencode" }
}

/// An event of a [`FakeThread`], as the thread route answers it.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FakeThreadEvent {
    pub seq: i64,
    pub r#type: String,
    pub command_id: Option<String>,
    pub payload: Map<String, Value>,
}

/// A chat's thread as the fake host holds it.
#[derive(Clone, Debug, PartialEq)]
pub struct FakeThread {
    pub seq: i64,
    pub runtime_mode: RuntimeMode,
    pub model: String,
    pub turns: Vec<Turn>,
    pub items: Vec<ThreadItem>,
    pub events: Vec<FakeThreadEvent>,
    pub history: Option<ThreadHistoryBounds>,
}

/// TS `PROVIDER_MODELS[agent]`: a provider's catalogue as the host's probes report it.
pub fn provider_models(agent: ScenarioAgent) -> Vec<ProviderModel> {
    let models = match agent {
        ScenarioAgent::Claude => json!([
            {
                "slug": "default", "name": "Default (recommended)", "subProvider": "claude-opus-5-5", "isDefault": true,
                "capabilities": { "optionDescriptors": [{ "id": "effort", "label": "Effort", "type": "select", "options": [{ "id": "low", "label": "Low" }, { "id": "high", "label": "High", "isDefault": true }] }] }
            },
            { "slug": "sonnet", "name": "Sonnet", "shortName": "Sonnet 5", "subProvider": "claude-sonnet-5", "capabilities": null },
            { "slug": "claude-opus-4-8", "name": "Opus 4.8", "isLegacy": true, "capabilities": null }
        ]),
        ScenarioAgent::Codex => json!([
            {
                "slug": "gpt-5.6-terra", "name": "GPT-5.6 Terra", "isDefault": true,
                "capabilities": { "optionDescriptors": [{ "id": "reasoningEffort", "label": "Reasoning", "type": "select", "options": [{ "id": "medium", "label": "Medium", "isDefault": true }, { "id": "high", "label": "High" }] }] }
            },
            { "slug": "gpt-5.6-luna", "name": "GPT-5.6 Luna", "capabilities": null }
        ]),
        ScenarioAgent::Grok => json!([{ "slug": "grok-build", "name": "Grok Build", "isDefault": true, "capabilities": null }]),
        ScenarioAgent::Opencode => json!([
            { "slug": "anthropic/claude-sonnet-5", "name": "Claude Sonnet 5", "subProvider": "anthropic", "isDefault": true, "capabilities": null }
        ]),
    };
    serde_json::from_value(models).expect("a constant table")
}

/// A chat to open on the fake host ([`FakeHost::add_chat`]).
#[derive(Clone, Debug, Default)]
pub struct ChatSeed {
    /// Default: Claude.
    pub agent: Option<ScenarioAgent>,
    /// Canonical project path ("" = no project).
    pub project: String,
    /// Default: the chat's id.
    pub title: Option<String>,
    /// Default: Full access.
    pub runtime_mode: Option<RuntimeMode>,
    pub owner: Option<SessionOwner>,
    pub lineage: Option<ThreadLineage>,
    /// Default: the agent's first model.
    pub model: Option<String>,
}

/// What [`FakeHost::settle`] stamps on the turn it ends.
#[derive(Clone, Debug, Default)]
pub struct SettleOptions {
    pub token_usage: Option<TurnTokenUsage>,
    pub total_cost_usd: Option<f64>,
    pub model: Option<String>,
    /// Default: completed.
    pub state: Option<TurnState>,
}

/// A turn posted to a chat.
#[derive(Clone, Debug, PartialEq)]
pub struct FakePost {
    pub session_id: String,
    pub body: Value,
}

/// A manifest pushed to the host.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FakePush {
    pub thread_id: String,
    pub tools: Vec<String>,
    pub deny: Vec<String>,
}

/// `AgentChatService::create_session`'s Agent Profile check (spec 2026-10-18 §5.5): a create naming a profile the store does not hold is refused
/// `PROFILE_NOT_FOUND`; `not_ready` names profiles whose preparation fails (`PROFILE_NOT_READY`), with the reason.
pub struct FakeHostProfiles {
    pub exists: Rc<dyn Fn(&str) -> LocalBoxFuture<'static, bool>>,
    pub not_ready: RefCell<IndexMap<String, String>>,
}

/// What [`FakeHost::register`] answers its routes with.
#[derive(Clone)]
pub struct FakeHostDeps {
    /// `GET /api/agent/providers`.
    pub providers: Rc<dyn Fn() -> Value>,
    /// A chat was deleted.
    pub closed: Rc<dyn Fn(&str)>,
}

/// A command's recorded answer.
#[derive(Clone)]
struct FakeReceipt {
    status: i64,
    body: Value,
}

/// The agent host as the daemon's routes see it: chat tabs (the session list), each tab's thread (turns, items, events by seq, command receipts,
/// `ifIdle`) and the provider snapshots. A turn runs until the test settles it with a final reply. Used as `Rc<FakeHost>`; no borrow of its maps
/// outlives a call. It is the [`LineageSessions`] of the delivery queue and the reply router (TS's `listing`).
pub struct FakeHost {
    pub tabs: RefCell<IndexMap<String, SessionSummary>>,
    pub threads: RefCell<IndexMap<String, FakeThread>>,
    /// Every accepted turn post, in order.
    pub posts: RefCell<Vec<FakePost>>,
    /// Manifests pushed to the host (applied in-session).
    pub pushes: RefCell<Vec<FakePush>>,
    /// Set by the world.
    pub profiles: RefCell<Option<Rc<FakeHostProfiles>>>,
    receipts: RefCell<IndexMap<String, FakeReceipt>>,
    post_waiters: RefCell<IndexMap<String, Vec<Deferred<()>>>>,
    ids: Cell<i64>,
    publish: Rc<dyn Fn(&str, Value)>,
}
impl FakeHost {
    /// No chats. `publish(type, payload)` puts an event on the bus.
    pub fn new(publish: Rc<dyn Fn(&str, Value)>) -> Rc<Self> {
        Rc::new(Self {
            tabs: RefCell::default(),
            threads: RefCell::default(),
            posts: RefCell::default(),
            pushes: RefCell::default(),
            profiles: RefCell::default(),
            receipts: RefCell::default(),
            post_waiters: RefCell::default(),
            ids: Cell::new(0),
            publish,
        })
    }

    /// TS `tabs.get(id)`.
    pub fn tab(&self, id: &str) -> Option<SessionSummary> {
        self.tabs.borrow().get(id).cloned()
    }

    /// Opens a chat with an empty thread; nothing goes out on the bus.
    pub fn add_chat(&self, id: &str, seed: ChatSeed) -> SessionSummary {
        todo!()
    }

    /// The chat's permission mode from now on.
    pub fn set_mode(&self, id: &str, mode: RuntimeMode) {
        todo!()
    }

    /// The history boundary the chat's snapshots carry.
    pub fn set_history(&self, id: &str, history: Option<ThreadHistoryBounds>) {
        todo!()
    }

    /// The chat's running (or pending) turn.
    pub fn running_turn(&self, id: &str) -> Option<Turn> {
        todo!()
    }

    /// The thread as the host answers it.
    pub fn snapshot(&self, id: &str) -> ThreadSnapshotPayload {
        todo!()
    }

    /// The tab's derived fields follow its thread; a `session.updated` goes out on the bus.
    pub fn touch(&self, id: &str) {
        todo!()
    }

    /// The user types into a chat (a user-authored turn: no exchange).
    pub fn user_turn(&self, id: &str, text: &str) {
        todo!()
    }

    /// [`Self::user_turn`] in plan mode (TS's `{ plan: true }`).
    pub fn user_plan_turn(&self, id: &str, text: &str) {
        todo!()
    }

    /// The chat's running turn ends with `reply` as its final message.
    pub fn settle(&self, id: &str, reply: &str, opts: SettleOptions) {
        todo!()
    }

    /// Resolves on the next turn posted to `id` after this call.
    pub fn next_post(&self, id: &str) -> Promise<()> {
        todo!()
    }

    /// The bodies posted to `id`, in order.
    pub fn posts_to(&self, id: &str) -> Vec<Value> {
        self.posts.borrow().iter().filter(|post| post.session_id == id).map(|post| post.body.clone()).collect()
    }

    /// The daemon's session and chat-proxy routes, answered from the host's memory.
    pub fn register(self: &Rc<Self>, app: &Fastify, deps: FakeHostDeps) {
        todo!()
    }
}
impl LineageSessions for FakeHost {
    fn get(&self, id: &str) -> Option<SessionSummary> {
        self.tab(id)
    }
    /// Every tab, whatever the project.
    fn list(&self, _project_path: Option<&str>) -> Vec<SessionSummary> {
        self.tabs.borrow().values().cloned().collect()
    }
}

// The world

/// The workspaces of a [`scenario_world`].
#[derive(Clone, Debug, Default)]
pub struct WorkspaceSeed {
    /// `<workspace>` → its project names.
    pub projects: IndexMap<String, Vec<String>>,
    /// `<workspace>` → its git account id: `acct-jasper` or `acct-acme`.
    pub git_accounts: IndexMap<String, String>,
}

struct CardWaiter {
    id: u64,
    take: Rc<dyn Fn(ToolApprovalSummary)>,
}

/// The approval cards opened on the bus.
#[derive(Default)]
pub struct CardWatch {
    opened: RefCell<Vec<ToolApprovalSummary>>,
    unread: RefCell<VecDeque<ToolApprovalSummary>>,
    waiters: RefCell<VecDeque<CardWaiter>>,
    next_waiter: Cell<u64>,
}
impl CardWatch {
    /// The next card opened (one already open and not handed out yet, or the next one). It is in line from the call on.
    pub fn next(&self) -> Promise<ToolApprovalSummary> {
        todo!()
    }
    /// Every card opened so far, in order.
    pub fn opened(&self) -> Vec<ToolApprovalSummary> {
        self.opened.borrow().clone()
    }
}

/// [`ScenarioWorld::workflows`].
#[derive(Clone)]
pub struct ScenarioWorkflows {
    pub service: Rc<WorkflowService>,
    pub run_store: Rc<FileRunStore>,
    pub secrets: Rc<WorkflowSecretsService>,
    pub daemon: Rc<WorkflowDaemon>,
}

/// A route's answer: its body as JSON, as text when it is none, null when it is empty.
#[derive(Clone, Debug, PartialEq)]
pub struct UserResponse {
    pub status: i64,
    pub body: Value,
}

/// What [`ScenarioWorld::carded`] answers.
#[derive(Clone, Debug, PartialEq)]
pub struct Carded {
    pub card: ToolApprovalSummary,
    pub result: CallToolResult,
    pub answered: ToolApprovalAnswerResponse,
}

/// The world, used as `Rc<ScenarioWorld>`; made by [`scenario_world`].
///
/// A call that answers a [`Promise`] is under way when it returns.
pub struct ScenarioWorld {
    pub root: String,
    pub workspaces_dir: String,
    pub appdir: String,
    pub homes: AgentHomes,
    pub host: Rc<FakeHost>,
    pub local: Fastify,
    pub remote: Fastify,
    /// The daemon's own in-process client over the unix app (the chat transport's and the engine's).
    pub internal_api: Rc<InjectDaemonApi>,
    pub runtime: Rc<AgentToolsRuntime>,
    pub saved_prompts: Rc<SavedPromptsService>,
    pub workflows: ScenarioWorkflows,
    pub agent_profile: Rc<AgentProfileService>,
    pub session_profiles: Rc<SessionProfileService>,
    pub lineage: Rc<LineageService>,
    pub router: Rc<ReplyRouter>,
    pub refresher: Rc<SessionToolsRefresher>,
    pub usage_tokens: Rc<UsageTokensScanner>,
    /// The quota snapshot `GET /api/usage` answers. A test may replace it.
    pub quota: Rc<RefCell<UsageResponse>>,
    /// The managed agent accounts `GET /api/agent-accounts` answers. A test may replace it.
    pub agent_accounts: Rc<RefCell<AgentAccountsResponse>>,
    /// Every event on the bus, in order.
    pub events: Rc<RefCell<Vec<EventMessage>>>,
    pub cards: Rc<CardWatch>,
    state: Rc<WorkflowStateStore>,
    disconnect_executor: Box<dyn Fn()>,
    /// Numbers the session-tool calls (`call-<n>`).
    calls: Cell<i64>,
    /// Numbers the `/mcp` requests.
    rpc: Cell<i64>,
    closed: Cell<bool>,
}
impl ScenarioWorld {
    /// The canonical path of a `workspace/project`.
    pub fn project(&self, name: &str) -> String {
        todo!()
    }

    /// A tool call from chat `thread_id`, through the socket-only session-tool route as the host makes it.
    pub fn chat(&self, thread_id: &str, name: &str, args: Value) -> Promise<Result<CallToolResult>> {
        todo!()
    }

    /// A tool call from an external MCP client, through `/mcp` on the remote app.
    pub fn external(&self, name: &str, args: Value) -> Promise<Result<CallToolResult>> {
        todo!()
    }

    /// The user answers a card on its card route (the GUI, remote app, no principal).
    pub fn answer(&self, card: &ToolApprovalSummary, answer: &ToolApprovalAnswer) -> Promise<Result<UserResponse>> {
        todo!()
    }

    /// The card a running call opens; fails at once when the call settles without one, naming `what`.
    pub async fn card_for(&self, pending: &Promise<Result<CallToolResult>>, what: &str) -> Result<ToolApprovalSummary> {
        todo!()
    }

    /// A chat call that opens exactly one card, which the user answers as given.
    pub async fn carded(&self, thread_id: &str, name: &str, args: Value, answer: ToolApprovalAnswer) -> Result<Carded> {
        todo!()
    }

    /// A chat call that must open no card (one that opens is denied and fails the test).
    pub async fn uncarded(&self, thread_id: &str, name: &str, args: Value) -> Result<CallToolResult> {
        todo!()
    }

    /// A GUI request on the remote app (the user's own principal).
    pub fn user(&self, options: impl Into<Inject>) -> Promise<Result<UserResponse>> {
        todo!()
    }

    /// Lets every queue lane, router evaluation and store write settle (no clock).
    pub async fn drain(&self) -> Result<()> {
        todo!()
    }

    /// Stops and flushes everything, then removes the world's directory. A second call does nothing.
    pub async fn close(&self) -> Result<()> {
        todo!()
    }
}

/// A world over a temp directory, started.
pub async fn scenario_world(seed: WorkspaceSeed) -> Result<Rc<ScenarioWorld>> {
    todo!()
}

/// A file under the world's home, its directories made.
pub async fn write_home_file(path: &str, text: &str) -> Result<()> {
    todo!()
}

/// A tool result's structured content; null when it has none. Indexing it answers null for a missing field.
pub fn out(result: &CallToolResult) -> Value {
    result.structured_content.clone().map_or(Value::Null, Value::Object)
}
