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
use crate::workflows::testing::daemon_harness::{FakeGitRemote, NoAccounts, NoUsage, flush_stores};
use fastify::{Fastify, FastifyOptions, Inject, Payload, Reply};
use indexmap::{IndexMap, IndexSet};
use mcp_sdk::types::CallToolResult;
use orq_agent_chat_1::agent_chat::lineage::{LineageService, LineageServiceOptions, LineageSessions};
use orq_agent_chat_5::agent_chat::service::{CreatedChildLink, created_child_lineage};
use orq_agent_chat_6::agent_chat::lineage_routes::{
    LineageRouteDeps, ReplySubscriptionRouteDeps, gate_session_create_body, principal_of, register_lineage_routes, register_reply_subscription_routes,
};
use orq_agent_chat_6::agent_chat::replies::{ReplyRouter, ReplyRouterOptions};
use orq_agent_host_support_1::agent_host::host_protocol::{SessionToolsRefreshApplied, SessionToolsRefreshResponse, daemon_routes_for_host};
use orq_agent_profile_1::agent_profile::convert::{ProfileConverterOptions, create_profile_converter};
use orq_agent_profile_2::agent_profile::daemon_mcp::{
    DaemonMcpDetector, DaemonMcpIdentity, DaemonMcpRoutesMode, DaemonMcpServersRoutesDeps, DaemonMcpSources, list_project_dirs,
    register_daemon_mcp_servers_routes,
};
use orq_agent_profile_2::agent_profile::routes::{AgentProfileRouteDeps, register_agent_profile_routes};
use orq_agent_profile_2::agent_profile::service::{AgentInstallInfo, AgentProfileService, AgentProfileServiceOptions};
use orq_agent_profile_adapters_2::agent_profile::adapters::claude::{ClaudeProfileAdapter, ClaudeProfileAdapterDeps};
use orq_agent_profile_infra_1::agent_profile::adapters::types::{AgentHomes, ProfileAdapter, ProfileAdapterContext, ProfileLogger};
use orq_agent_profile_infra_1::agent_profile::infra::backups::{ProfileBackups, ProfileBackupsOptions};
use orq_agent_profile_infra_2::agent_profile::infra::stash::{ProfileStash, ProfileStashOptions};
use orq_api_5::api_pkg::{
    AgentAccountsResponse, AgentProfileAgentId, EventMessage, RegistryKind, SessionOwner, SessionStatus, SessionSummary, UsageResponse,
};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    AgentChatSessionSummaryFields, AgentChatToolApprovalEventPayload, LatestTurnSummary, ProviderModel, RuntimeMode,
    TOOL_APPROVAL_EVENT_TYPE, ThreadHistoryBounds, ThreadItem, ThreadLineage, ThreadLineageRelation, ThreadSessionStatus, ThreadSnapshotPayload,
    ToolApprovalAnswer, ToolApprovalAnswerResponse, ToolApprovalDecision, ToolApprovalSummary, Turn, TurnState, TurnTokenUsage, agent_chat_routes,
    thread_head_of, thread_head_query_of,
};
use orq_auth_1::agent_tools::approval_port::{
    AgentToolsRuntime, AgentToolsRuntimeDeps, AgentToolsTab, canonical_project_path, connect_executor, create_agent_tools_runtime,
};
use orq_auth_1::agent_tools::routes::register_agent_tools_runtime_routes;
use orq_auth_1::session_tools::route::{SessionToolRouteDeps, SessionToolThread, register_session_tools_route};
use orq_auth_1::session_tools::session_tools_refresh::{
    SessionToolsManifestRouteDeps, SessionToolsRefreshDeps, SessionToolsRefreshThread, SessionToolsRefresher, register_session_tools_manifest_route,
};
use orq_config_3::config_pkg::{
    AgentAdapterId,
    WorkspaceMeta, agent_chat_merge_outbox_file, agent_chat_reply_outbox_file, agent_chat_threads_dir, agent_profile_backups_dir,
    agent_profile_imports_dir, agent_profile_stash_dir, saved_prompts_path, usage_tokens_cache_file, workflow_runs_dir, workflow_secrets_path,
    workflow_state_path, workflows_path,
};
use orq_mcp_6::mcp::daemon_api::{DaemonApi, InjectDaemonApi, InjectDaemonApiOptions, LivePath};
use orq_mcp_6::mcp::principal::{register_principal_hook, register_remote_field_stripping};
use orq_mcp_7::mcp::executor::executor_ports;
use orq_mcp_7::mcp::server::{McpDeps, register_mcp};
use orq_mcp_7::session_profiles::routes::{SessionProfileRouteDeps, register_session_profile_routes};
use orq_mcp_catalog_1::mcp::catalog::contract::Audience;
use orq_mcp_catalog_2::mcp::catalog::catalog_for;
use orq_root_2::usage_chat_threads::{ChatThreadUsageScanner, ChatThreadUsageScannerOptions};
use orq_root_2::usage_tokens::{UsageTokensScanner, UsageTokensScannerOptions};
use orq_root_3::broadcaster::{Broadcaster, sink};
use orq_root_3::git::GitService;
use orq_root_3::saved_prompts::{SavedPromptRoutesDeps, SavedPromptsService, SavedPromptsServiceOptions, register_saved_prompt_routes};
use orq_session_profiles_1::session_profiles::store::{SessionProfileStore, SessionProfileStoreOptions};
use orq_session_profiles_3::session_profiles::launch::SessionProfileNames;
use orq_session_profiles_3::session_profiles::service::{SessionProfileService, SessionProfileServiceOptions};
use orq_workflows_1::workflows::contracts::SavedPromptBody;
use orq_workflows_2::workflows::routes::{WorkflowRouteDeps, register_workflow_routes};
use orq_workflows_2::workflows::run_store::{FileRunStore, RunStoreOptions};
use orq_workflows_2::workflows::secrets::{WorkflowSecretsService, WorkflowSecretsServiceOptions};
use orq_workflows_2::workflows::service::{WorkflowEventsInput, WorkflowService, WorkflowServiceOptions, publish_workflow_events};
use orq_workflows_2::workflows::state_store::{WorkflowStateStore, WorkflowStateStoreOptions};
use orq_workflows_4::workflows::daemon_wiring::{WorkflowDaemon, WorkflowDaemonDeps, create_workflow_daemon};
use orq_workflows_agent_3::workflows::agent::validation_catalog::ValidationCatalog;
use orq_workflows_testing_1::workflows::testing::fakes::silent_logger;
use rt::console::silent;
use rt::date::Date;
use rt::fs::{self, MkdirOptions, RmOptions};
use rt::path::{dirname, join};
use rt::promise::{Deferred, race};
use rt::time::now_ms;
use rt::{Error, LocalBoxFuture, Promise, Result, json as js, num, os, str16, uri};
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

impl FakeThread {
    fn active(&self) -> Option<&Turn> {
        self.turns.iter().find(|turn| matches!(turn.state, TurnState::Running | TurnState::Pending))
    }
}

/// TS `AGENT_NAMES[agent]`.
fn agent_name(agent: ScenarioAgent) -> &'static str {
    match agent {
        ScenarioAgent::Claude => "Claude Code",
        ScenarioAgent::Codex => "Codex",
        ScenarioAgent::Grok => "Grok Build",
        ScenarioAgent::Opencode => "OpenCode",
    }
}
const AGENTS: [ScenarioAgent; 4] = [ScenarioAgent::Claude, ScenarioAgent::Codex, ScenarioAgent::Grok, ScenarioAgent::Opencode];

/// When everything of the fake host was made.
const CREATED_AT: &str = "2026-10-15T00:00:00.000Z";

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
    /// The tabs opened by an unattended launch: TS's `unattended: true` on the tab, which [`SessionSummary`] has no field for.
    pub unattended: RefCell<IndexSet<String>>,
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
            unattended: RefCell::default(),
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

    /// The tab as the daemon's routes and events carry it.
    fn tab_json(&self, id: &str) -> Option<Value> {
        let mut tab = js::to_value(&self.tab(id)?);
        if self.unattended.borrow().contains(id) {
            tab["unattended"] = true.into();
        }
        Some(tab)
    }

    /// `(ids += 1)`.
    fn next_id(&self) -> i64 {
        self.ids.set(self.ids.get() + 1);
        self.ids.get()
    }

    /// Opens a chat with an empty thread; nothing goes out on the bus.
    pub fn add_chat(&self, id: &str, seed: ChatSeed) -> SessionSummary {
        let agent = seed.agent.unwrap_or(ScenarioAgent::Claude);
        let tab = SessionSummary {
            id: id.to_owned(),
            kind: RegistryKind::AgentChat,
            ref_id: agent.as_str().to_owned(),
            title: seed.title.unwrap_or_else(|| id.to_owned()),
            project_path: seed.project.clone(),
            cwd: seed.project,
            cols: 0,
            rows: 0,
            status: SessionStatus::Running,
            order: self.tabs.borrow().len() as i64,
            created_at: CREATED_AT.to_owned(),
            chat: AgentChatSessionSummaryFields { chat_session_status: Some(ThreadSessionStatus::Ready), ..Default::default() },
            owner: seed.owner,
            lineage: seed.lineage,
            ..Default::default()
        };
        self.tabs.borrow_mut().insert(id.to_owned(), tab.clone());
        let thread = FakeThread {
            seq: 1,
            runtime_mode: seed.runtime_mode.unwrap_or(RuntimeMode::FullAccess),
            model: seed.model.unwrap_or_else(|| provider_models(agent)[0].slug.clone()),
            turns: Vec::new(),
            items: Vec::new(),
            events: Vec::new(),
            history: None,
        };
        self.threads.borrow_mut().insert(id.to_owned(), thread);
        tab
    }

    /// The chat's permission mode from now on.
    pub fn set_mode(&self, id: &str, mode: RuntimeMode) {
        self.threads.borrow_mut()[id].runtime_mode = mode;
    }

    /// The history boundary the chat's snapshots carry.
    pub fn set_history(&self, id: &str, history: Option<ThreadHistoryBounds>) {
        self.threads.borrow_mut()[id].history = history;
    }

    /// The chat's running (or pending) turn.
    pub fn running_turn(&self, id: &str) -> Option<Turn> {
        self.threads.borrow()[id].active().cloned()
    }

    /// The thread as the host answers it.
    pub fn snapshot(&self, id: &str) -> ThreadSnapshotPayload {
        let (thread, tab) = (self.threads.borrow()[id].clone(), self.tabs.borrow()[id].clone());
        let running = thread.active();
        let head = json!({
            "id": id, "projectPath": tab.project_path, "cwd": tab.cwd, "title": tab.title, "adapter": tab.ref_id, "refId": tab.ref_id,
            "accountId": tab.account_id.unwrap_or_default(), "home": "system",
            "modelSelection": { "model": thread.model, "options": [] }, "runtimeMode": thread.runtime_mode,
            "session": {
                "status": if running.is_some() { "running" } else { "ready" },
                "activeTurnId": running.and_then(|turn| turn.turn_id.clone()),
                "lastError": null,
            },
            "turnCount": thread.turns.len(), "seq": thread.seq, "createdAt": CREATED_AT, "updatedAt": CREATED_AT,
        });
        ThreadSnapshotPayload {
            head: js::from_value(head).expect("a thread head"),
            items: thread.items,
            turns: thread.turns,
            checkpoints: Vec::new(),
            pending: Default::default(),
            roster: Vec::new(),
            seq: thread.seq,
            history: thread.history,
            goal: None,
            answered_approvals: None,
            answered_questions: None,
            omitted_agent_ids: None,
            origin: rt::Origin::new(),
        }
    }

    /// The tab's derived fields follow its thread; a `session.updated` goes out on the bus.
    pub fn touch(&self, id: &str) {
        {
            let (mut tabs, threads) = (self.tabs.borrow_mut(), self.threads.borrow());
            if let (Some(tab), Some(thread)) = (tabs.get_mut(id), threads.get(id)) {
                tab.chat.chat_session_status = Some(if thread.active().is_some() { ThreadSessionStatus::Running } else { ThreadSessionStatus::Ready });
                if let Some(last) = thread.turns.last() {
                    tab.chat.latest_turn = Some(Some(LatestTurnSummary {
                        turn_id: last.turn_id.clone(),
                        state: last.state,
                        started_at: last.started_at.clone(),
                        completed_at: last.completed_at.clone(),
                        origin: rt::Origin::new(),
                    }));
                }
            }
        }
        (self.publish)("session.updated", self.tab_json(id).unwrap_or_else(|| json!({ "id": id })));
    }

    fn start_turn(&self, session_id: &str, body: &Value, command_id: Option<&str>) {
        let mut threads = self.threads.borrow_mut();
        let thread = &mut threads[session_id];
        let n = self.next_id();
        let message_id = format!("msg-{n}");
        let running = thread.active().map(|turn| turn.turn_id.clone());
        let running_id = running.clone().flatten();
        let interaction_mode = if body.get("interactionMode").and_then(Value::as_str) == Some("plan") { "plan" } else { "default" };
        thread.seq += 1;
        let mut payload = Map::from_iter([("messageId".to_owned(), json!(message_id)), ("role".to_owned(), json!("user"))]);
        if let Some(input) = body.get("input") {
            payload.insert("text".to_owned(), input.clone());
        }
        payload.insert("turnId".to_owned(), json!(running_id));
        let command_id = command_id.map(str::to_owned);
        thread.events.push(FakeThreadEvent { seq: thread.seq, r#type: "thread.message-sent".to_owned(), command_id: command_id.clone(), payload });
        let mut item = json!({
            "kind": "message", "id": message_id, "role": "user", "text": body.get("input"), "turnId": running_id, "streaming": false,
            "createdAt": "t", "updatedAt": "t", "interactionMode": interaction_mode,
        });
        if let Some(context) = body.get("context").filter(|context| js::truthy(context)) {
            item["context"] = context.clone();
        }
        thread.items.push(js::from_value(item).expect("a message item"));
        if running.is_none() {
            thread.seq += 1;
            let turn_id = format!("turn-{n}");
            let payload = Map::from_iter([("turnId".to_owned(), Value::Null), ("messageId".to_owned(), json!(message_id))]);
            thread.events.push(FakeThreadEvent { seq: thread.seq, r#type: "thread.turn-start-requested".to_owned(), command_id, payload });
            let mut turn = json!({
                "turnId": turn_id, "state": "running", "turnCount": thread.turns.len() + 1, "requestedAt": "t", "startedAt": "t", "completedAt": null,
                "assistantMessageId": null, "userMessageId": message_id, "interactionMode": interaction_mode,
            });
            if let Some(caused_by) = body.get("causedBy").filter(|caused_by| js::truthy(caused_by)) {
                turn["causedBy"] = caused_by.clone();
            }
            thread.turns.push(js::from_value(turn).expect("a turn"));
        }
    }

    /// The user types into a chat (a user-authored turn: no exchange).
    pub fn user_turn(&self, id: &str, text: &str) {
        self.start_turn(id, &json!({ "input": text, "interactionMode": "default" }), None);
        self.touch(id);
    }

    /// [`Self::user_turn`] in plan mode (TS's `{ plan: true }`).
    pub fn user_plan_turn(&self, id: &str, text: &str) {
        self.start_turn(id, &json!({ "input": text, "interactionMode": "plan" }), None);
        self.touch(id);
    }

    /// The chat's running turn ends with `reply` as its final message.
    pub fn settle(&self, id: &str, reply: &str, opts: SettleOptions) {
        {
            let mut threads = self.threads.borrow_mut();
            let thread = &mut threads[id];
            let turn = thread.turns.iter_mut().find(|turn| matches!(turn.state, TurnState::Running | TurnState::Pending)).expect("a running turn");
            turn.state = opts.state.unwrap_or(TurnState::Completed);
            turn.completed_at = Some("t".to_owned());
            if opts.token_usage.is_some() {
                turn.token_usage = opts.token_usage;
            }
            if opts.total_cost_usd.is_some() {
                turn.total_cost_usd = opts.total_cost_usd;
            }
            if let Some(model) = opts.model.filter(|model| !model.is_empty()) {
                turn.model = Some(model);
            }
            let turn_id = turn.turn_id.clone();
            let item = json!({
                "kind": "message", "id": format!("a-{}", turn_id.as_deref().unwrap_or("null")), "role": "assistant", "text": reply, "turnId": turn_id,
                "streaming": false, "createdAt": "t", "updatedAt": "t",
            });
            thread.items.push(js::from_value(item).expect("a message item"));
            thread.seq += 1;
        }
        self.touch(id);
    }

    /// Resolves on the next turn posted to `id` after this call.
    pub fn next_post(&self, id: &str) -> Promise<()> {
        let posted = Deferred::new();
        self.post_waiters.borrow_mut().entry(id.to_owned()).or_default().push(posted.clone());
        posted.promise()
    }

    /// The bodies posted to `id`, in order.
    pub fn posts_to(&self, id: &str) -> Vec<Value> {
        self.posts.borrow().iter().filter(|post| post.session_id == id).map(|post| post.body.clone()).collect()
    }

    /// The daemon's session and chat-proxy routes, answered from the host's memory.
    pub fn register(self: &Rc<Self>, app: &Fastify, deps: FakeHostDeps) {
        let this = self.clone();
        app.get("/api/sessions", move |request, _| {
            let project = request.query_str("projectPath").filter(|path| !path.is_empty());
            let ids: Vec<String> = {
                let tabs = this.tabs.borrow();
                tabs.values().filter(|tab| project.as_ref().is_none_or(|project| tab.project_path == *project)).map(|tab| tab.id.clone()).collect()
            };
            let rows: Vec<Value> = ids.iter().filter_map(|id| this.tab_json(id)).collect();
            async move { Ok(Value::Array(rows)) }
        });
        // `POST /api/sessions` for a chat tab: the lineage gate (`register_lineage_routes`' preHandler) ran first; this stands in for
        // `AgentChatService::create_session`'s lineage stamping.
        let this = self.clone();
        app.post("/api/sessions", move |request, reply| {
            let this = this.clone();
            async move {
                // Defence in depth: the real route's gate already ran in the preHandler.
                let body = gate_session_create_body(request.body_value().unwrap_or_default(), principal_of(&request).as_ref());
                this.create_session(&body, &reply).await
            }
        });
        let this = self.clone();
        app.put("/api/sessions/:id", move |request, reply| {
            let id = request.param("id").to_owned();
            let title = request.body_value().and_then(|body| body.get("title").filter(|title| !title.is_null()).map(js::string));
            let renamed = this.tabs.borrow_mut().get_mut(&id).map(|tab| tab.title = title.unwrap_or_else(|| tab.title.clone()));
            let answer = match renamed.and_then(|()| this.tab_json(&id)) {
                Some(tab) => Ok(Payload::Json(tab)),
                None => reply.code(404).send(()),
            };
            async move { answer }
        });
        let this = self.clone();
        let closed = deps.closed;
        app.delete("/api/sessions/:id", move |request, reply| {
            let id = request.param("id").to_owned();
            let had = this.tabs.borrow_mut().shift_remove(&id).is_some();
            let answer = if had {
                this.threads.borrow_mut().shift_remove(&id);
                this.unattended.borrow_mut().shift_remove(&id);
                closed(&id);
                (this.publish)("session.closed", json!({ "id": id }));
                reply.code(204).send(())
            } else {
                reply.code(404).send(())
            };
            async move { answer }
        });
        let providers = deps.providers;
        app.get(agent_chat_routes::PROVIDERS, move |_, _| {
            let providers = providers();
            async move { Ok(providers) }
        });
        let this = self.clone();
        app.get(&pattern(agent_chat_routes::thread(":id")), move |request, reply| {
            let id = request.param("id");
            let thread = this.threads.borrow().get(id).cloned();
            let answer = match (thread, request.query_str("after")) {
                (None, _) => not_found(&reply),
                (Some(thread), Some(after)) => {
                    let after = num::number(&after);
                    let events: Vec<&FakeThreadEvent> = thread.events.iter().filter(|event| event.seq as f64 > after).collect();
                    Ok(Payload::Json(json!({ "kind": "events", "seq": thread.seq, "events": events })))
                }
                (Some(_), None) => Ok(Payload::Json(json!({ "kind": "snapshot", "thread": js::to_value(&this.snapshot(id)) }))),
            };
            async move { answer }
        });
        // The head, as the daemon derives it from a snapshot (its fallback for a host without `/head`).
        let this = self.clone();
        app.get(&pattern(agent_chat_routes::thread_head(":id")), move |request, reply| {
            let id = request.param("id");
            let known = this.threads.borrow().contains_key(id);
            let answer = if known {
                Ok(Payload::json(&thread_head_of(&this.snapshot(id), &thread_head_query_of(|name| request.query_str(name)))))
            } else {
                not_found(&reply)
            };
            async move { answer }
        });
        let this = self.clone();
        app.post(&pattern(agent_chat_routes::turn(":id")), move |request, reply| {
            let answer = this.take_turn(request.param("id"), request.body_value().unwrap_or_default(), &reply);
            async move { answer }
        });
        let this = self.clone();
        app.post(&pattern(agent_chat_routes::interrupt(":id")), move |request, reply| {
            let id = request.param("id");
            let interrupted = this.threads.borrow_mut().get_mut(id).map(|thread| {
                let running = thread.turns.iter_mut().find(|turn| matches!(turn.state, TurnState::Running | TurnState::Pending));
                let was_running = running.is_some();
                if let Some(running) = running {
                    running.state = TurnState::Interrupted;
                    running.completed_at = Some("t".to_owned());
                    thread.seq += 1;
                }
                (was_running, thread.seq)
            });
            let answer = match interrupted {
                None => not_found(&reply),
                Some((was_running, seq)) => {
                    if was_running {
                        this.touch(id);
                    }
                    Ok(Payload::Json(json!({ "seq": seq })))
                }
            };
            async move { answer }
        });
        // The host's search index: every message containing the query, in every thread (or one project's).
        let this = self.clone();
        app.get(agent_chat_routes::SEARCH, move |request, _| {
            let query = request.query_str("q").unwrap_or_default();
            let limit = request.query_str("limit").map_or(50.0, |limit| num::number(&limit));
            let hits = this.search(&query.to_lowercase(), request.query_str("projectPath").filter(|path| !path.is_empty()).as_deref());
            // `hits.slice(0, limit)`: NaN is 0, a negative one counts from the end.
            let count = hits.len() as f64;
            let end = if limit.is_nan() { 0.0 } else if limit < 0.0 { (count + limit.trunc()).max(0.0) } else { limit.trunc().min(count) };
            let truncated = count > limit;
            let answer = json!({ "query": query, "hits": &hits[..end as usize], "truncated": truncated, "indexed": true });
            async move { Ok(answer) }
        });
        app.get("/api/agents/conversations", |_, _| async { Ok(json!({ "conversations": [] })) });
    }

    async fn create_session(&self, body: &Value, reply: &Reply) -> Result<Payload> {
        let refuse = |code: &str, message: &str| reply.code(400).send(json!({ "code": code, "message": message }));
        let text = |value: &Value, name: &str| value.get(name).and_then(Value::as_str).map(str::to_owned);
        if text(body, "kind").as_deref() != Some("agent-chat") {
            return refuse("SESSION_UNAVAILABLE", "Only chat tabs in scenarios.");
        }
        let project = text(body, "projectPath").filter(|path| !path.is_empty() && fs::sync::exists(path));
        let Some(project) = project else { return refuse("SESSION_UNAVAILABLE", "No such project.") };
        let fields = body.get("chat").filter(|fields| !fields.is_null()).cloned().unwrap_or_else(|| json!({}));
        let profile_id = text(body, "profileId");
        if let Some(profile_id) = &profile_id {
            let profiles = self.profiles.borrow().clone();
            let exists = match &profiles {
                Some(profiles) => (profiles.exists)(profile_id).await,
                None => false,
            };
            if !exists {
                return refuse("PROFILE_NOT_FOUND", &format!("No Agent Profile \"{profile_id}\"."));
            }
            let reason = profiles.and_then(|profiles| profiles.not_ready.borrow().get(profile_id).cloned());
            if let Some(reason) = reason.filter(|reason| !reason.is_empty()) {
                return refuse("PROFILE_NOT_READY", &reason);
            }
        }
        let mut lineage = None;
        if let Some(asked) = fields.get("lineage").filter(|lineage| js::truthy(lineage)) {
            let parent = text(asked, "parentThreadId").and_then(|id| self.tab(&id));
            let Some(parent) = parent else { return refuse("INVALID_LINEAGE", "lineage must name a chat session as parent.") };
            let relation = match text(asked, "relation").as_deref() {
                Some("delegate") => ThreadLineageRelation::Delegate,
                Some("opened") => ThreadLineageRelation::Opened,
                _ => return refuse("INVALID_LINEAGE", "relation must be delegate or opened."),
            };
            // The service's own stamping (depth, agent_created, the inherited workflow-ownership marker).
            let link = CreatedChildLink { relation, agent_created: asked.get("agentCreated") == Some(&Value::Bool(true)) };
            lineage = Some(created_child_lineage(&parent, link, &|id| self.tab(id), CREATED_AT));
        }
        let agent = match text(body, "refId") {
            None => None,
            // TS reads the first model of an agent it has no list of.
            Some(agent) => {
                Some(ScenarioAgent::from_name(&agent).ok_or_else(|| Error::type_error("Cannot read properties of undefined (reading '0')"))?)
            }
        };
        let id = format!("chat-{}", self.next_id());
        self.add_chat(
            &id,
            ChatSeed {
                agent,
                project,
                title: text(body, "title"),
                runtime_mode: text(&fields, "runtimeMode").and_then(|mode| RuntimeMode::from_name(&mode)),
                owner: body.get("owner").filter(|owner| js::truthy(owner)).and_then(|owner| js::from_ref(owner).ok()),
                lineage,
                model: fields.get("modelSelection").and_then(|selection| text(selection, "model")),
            },
        );
        // The tab record mirrors the profile (`null` = Global) and an unattended launch.
        if let Some(tab) = self.tabs.borrow_mut().get_mut(&id) {
            if let Some(cwd) = text(body, "cwd").filter(|cwd| !cwd.is_empty()) {
                tab.cwd = cwd;
            }
            tab.profile_id = Some(profile_id);
        }
        if fields.get("unattended") == Some(&Value::Bool(true)) {
            self.unattended.borrow_mut().insert(id.clone());
        }
        self.touch(&id);
        Ok(self.tab_json(&id).map_or(Payload::Undefined, Payload::Json))
    }

    /// The turn route: a command answered before gets its answer again.
    fn take_turn(&self, id: &str, body: Value, reply: &Reply) -> Result<Payload> {
        if !self.threads.borrow().contains_key(id) {
            return not_found(reply);
        }
        let command_id = body.get("commandId").and_then(Value::as_str).map(str::to_owned);
        let recorded = command_id.as_ref().and_then(|command_id| self.receipts.borrow().get(command_id).cloned());
        if let Some(recorded) = recorded {
            return reply.code(recorded.status).send(recorded.body);
        }
        if body.get("ifIdle") == Some(&Value::Bool(true)) && self.running_turn(id).is_some() {
            return reply.code(409).send(json!({ "error": { "code": "TURN_NOT_IDLE", "message": "working" } }));
        }
        self.posts.borrow_mut().push(FakePost { session_id: id.to_owned(), body: body.clone() });
        self.start_turn(id, &body, command_id.as_deref());
        let waiting = self.post_waiters.borrow_mut().get_mut(id).map(std::mem::take).unwrap_or_default();
        for wake in waiting {
            wake.resolve(());
        }
        let answer = json!({ "seq": self.threads.borrow()[id].seq });
        if let Some(command_id) = command_id.filter(|command_id| !command_id.is_empty()) {
            self.receipts.borrow_mut().insert(command_id, FakeReceipt { status: 200, body: answer.clone() });
        }
        self.touch(id);
        Ok(Payload::Json(answer))
    }

    /// The messages containing `query` (lower case), as the search route lists them.
    fn search(&self, query: &str, project_path: Option<&str>) -> Vec<Value> {
        let (tabs, threads) = (self.tabs.borrow(), self.threads.borrow());
        let mut hits = Vec::new();
        for (thread_id, thread) in threads.iter() {
            let Some(tab) = tabs.get(thread_id).filter(|tab| project_path.is_none_or(|project| tab.project_path == project)) else { continue };
            for item in &thread.items {
                let ThreadItem::Message(item) = item else { continue };
                if item.text.to_lowercase().contains(query) {
                    hits.push(json!({
                        "threadId": thread_id, "projectPath": tab.project_path, "title": tab.title, "turnId": item.turn_id, "ordinal": null,
                        "kind": "message", "id": item.id, "role": item.role, "activityKind": null, "snippet": item.text, "at": CREATED_AT, "seq": thread.seq,
                    }));
                }
            }
        }
        hits
    }
}
fn not_found(reply: &Reply) -> Result<Payload> {
    reply.code(404).send(json!({ "error": { "code": "THREAD_NOT_FOUND", "message": "No chat session with that id." } }))
}
/// A route built from `":id"`, its colon as the router reads it.
fn pattern(route: String) -> String {
    uri::decode_uri_component(&route).unwrap_or(route)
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
    fn waiter_id(&self) -> u64 {
        self.next_waiter.set(self.next_waiter.get() + 1);
        self.next_waiter.get()
    }
    /// An `opened` payload on the bus: to the first in line, else kept.
    fn card_opened(&self, card: ToolApprovalSummary) {
        self.opened.borrow_mut().push(card.clone());
        let waiter = self.waiters.borrow_mut().pop_front();
        match waiter {
            Some(waiter) => (waiter.take)(card),
            None => self.unread.borrow_mut().push_back(card),
        }
    }
    fn none_unread(&self) -> Result<()> {
        if self.unread.borrow().is_empty() { Ok(()) } else { Err(Error::new("a card from an earlier call is still unanswered")) }
    }
    /// The next card opened (one already open and not handed out yet, or the next one). It is in line from the call on.
    pub fn next(&self) -> Promise<ToolApprovalSummary> {
        let unread = self.unread.borrow_mut().pop_front();
        if let Some(card) = unread {
            return Promise::resolved(card);
        }
        let opened = Deferred::new();
        let promise = opened.promise();
        let take = Rc::new(move |card| {
            opened.resolve(card);
        });
        self.waiters.borrow_mut().push_back(CardWaiter { id: self.waiter_id(), take });
        promise
    }
    /// Every card opened so far, in order.
    pub fn opened(&self) -> Vec<ToolApprovalSummary> {
        self.opened.borrow().clone()
    }
}

/// First in line for every card while [`ScenarioWorld::uncarded`]'s call runs: each is denied at once.
struct CardGuard {
    id: u64,
    cards: Rc<CardWatch>,
    remote: Fastify,
    unexpected: RefCell<Vec<ToolApprovalSummary>>,
}
impl CardGuard {
    fn stand(self: &Rc<Self>) {
        let this = self.clone();
        let take = Rc::new(move |card: ToolApprovalSummary| {
            this.unexpected.borrow_mut().push(card.clone());
            let deny = ToolApprovalAnswer {
                decision: ToolApprovalDecision::Deny,
                grant: None,
                remember: false,
                reason: Some("unexpected card".to_owned()),
                secrets: None,
            };
            post_answer(&this.remote, &card, &deny).detach();
            this.stand();
        });
        self.cards.waiters.borrow_mut().push_front(CardWaiter { id: self.id, take });
    }
    fn leave(&self) {
        self.cards.waiters.borrow_mut().retain(|waiter| waiter.id != self.id);
    }
}

/// The user's answer to a card, on its card route.
fn post_answer(remote: &Fastify, card: &ToolApprovalSummary, answer: &ToolApprovalAnswer) -> Promise<Result<UserResponse>> {
    request_as_user(remote, Inject::post(agent_chat_routes::tool_approval(&card.thread_id, &card.approval_id)).json(answer))
}

fn request_as_user(remote: &Fastify, options: Inject) -> Promise<Result<UserResponse>> {
    let response = remote.inject(options);
    rt::spawn(async move {
        let response = response.await?;
        let body = match response.body() {
            "" => Value::Null,
            text => js::parse(text).unwrap_or_else(|_| text.into()),
        };
        Ok(UserResponse { status: response.status_code, body })
    })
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
        let mut names = name.split('/');
        join(&[&self.workspaces_dir, names.next().unwrap_or_default(), names.next().unwrap_or_default()])
    }

    /// A tool call from chat `thread_id`, through the socket-only session-tool route as the host makes it.
    pub fn chat(&self, thread_id: &str, name: &str, args: Value) -> Promise<Result<CallToolResult>> {
        self.calls.set(self.calls.get() + 1);
        let payload = json!({ "threadId": thread_id, "callId": format!("call-{}", self.calls.get()), "name": name, "arguments": args });
        let request = Inject::post(daemon_routes_for_host::SESSION_TOOL_CALL)
            .header("authorization", HOST_BEARER)
            .header("content-type", "application/json")
            .payload(js::stringify(&payload));
        let response = self.local.inject(request);
        rt::spawn(async move {
            let response = response.await?;
            if response.status_code != 200 {
                return Err(Error::new(format!("session-tool route answered {}: {}", response.status_code, response.body())));
            }
            response.json_as()
        })
    }

    /// A tool call from an external MCP client, through `/mcp` on the remote app.
    pub fn external(&self, name: &str, args: Value) -> Promise<Result<CallToolResult>> {
        self.rpc.set(self.rpc.get() + 1);
        let payload = json!({ "jsonrpc": "2.0", "id": self.rpc.get(), "method": "tools/call", "params": { "name": name, "arguments": args } });
        let request = Inject::post("/mcp")
            .header("accept", "application/json, text/event-stream")
            .header("content-type", "application/json")
            .payload(payload);
        let response = self.remote.inject(request);
        rt::spawn(async move {
            let response = response.await?;
            if response.status_code != 200 {
                return Err(Error::new(format!("/mcp answered {}: {}", response.status_code, response.body())));
            }
            let envelope = response.json()?;
            match envelope.get("result").filter(|result| js::truthy(result)) {
                Some(result) => js::from_ref(result),
                None => Err(Error::new(format!("/mcp error: {}", response.body()))),
            }
        })
    }

    /// The user answers a card on its card route (the GUI, remote app, no principal).
    pub fn answer(&self, card: &ToolApprovalSummary, answer: &ToolApprovalAnswer) -> Promise<Result<UserResponse>> {
        post_answer(&self.remote, card, answer)
    }

    /// The card a running call opens; fails at once when the call settles without one, naming `what`.
    pub async fn card_for(&self, pending: &Promise<Result<CallToolResult>>, what: &str) -> Result<ToolApprovalSummary> {
        #[derive(Clone)]
        enum First {
            Card(Box<ToolApprovalSummary>),
            Answered(Result<CallToolResult>),
        }
        let (waiter, pending) = (self.cards.next(), pending.clone());
        let opens: LocalBoxFuture<'static, First> = Box::pin(async move { First::Card(Box::new(waiter.await)) });
        let answers: LocalBoxFuture<'static, First> = Box::pin(async move { First::Answered(pending.await) });
        match race([opens, answers]).await {
            First::Card(card) => Ok(*card),
            First::Answered(result) => {
                let result = result?;
                // Withdraw the waiter, so a later card is not handed to it.
                self.cards.waiters.borrow_mut().clear();
                let answer = result.structured_content.as_ref().map_or_else(|| "undefined".to_owned(), js::stringify);
                Err(Error::new(format!("{what} opened no card; it answered {}", str16::slice(&answer, 0, 400))))
            }
        }
    }

    /// A chat call that opens exactly one card, which the user answers as given.
    pub async fn carded(&self, thread_id: &str, name: &str, args: Value, answer: ToolApprovalAnswer) -> Result<Carded> {
        self.cards.none_unread()?;
        let pending = self.chat(thread_id, name, args);
        let card = self.card_for(&pending, name).await?;
        let answered = self.answer(&card, &answer).await?;
        if answered.status != 200 {
            return Err(Error::new(js::stringify(&answered.body)));
        }
        Ok(Carded { card, result: pending.await?, answered: js::from_value(answered.body)? })
    }

    /// A chat call that must open no card (one that opens is denied and fails the test).
    pub async fn uncarded(&self, thread_id: &str, name: &str, args: Value) -> Result<CallToolResult> {
        self.cards.none_unread()?;
        let guard = Rc::new(CardGuard {
            id: self.cards.waiter_id(),
            cards: self.cards.clone(),
            remote: self.remote.clone(),
            unexpected: RefCell::default(),
        });
        guard.stand();
        let result = self.chat(thread_id, name, args).await;
        guard.leave();
        if !guard.unexpected.borrow().is_empty() {
            return Err(Error::new("the call opened a card"));
        }
        result
    }

    /// A GUI request on the remote app (the user's own principal).
    pub fn user(&self, options: impl Into<Inject>) -> Promise<Result<UserResponse>> {
        request_as_user(&self.remote, options.into())
    }

    /// Lets every queue lane, router evaluation and store write settle (no clock).
    pub async fn drain(&self) -> Result<()> {
        loop {
            self.lineage.when_idle().await;
            self.router.when_idle().await;
            if !self.lineage.has_work_in_flight() && !self.router.has_work_in_flight() {
                return Ok(());
            }
        }
    }

    /// Stops and flushes everything, then removes the world's directory. A second call does nothing.
    pub async fn close(&self) -> Result<()> {
        if self.closed.replace(true) {
            return Ok(());
        }
        self.refresher.stop();
        (self.disconnect_executor)();
        self.runtime.shutdown().await;
        self.lineage.stop().await?;
        self.workflows.daemon.stop().await?;
        flush_stores(&self.workflows.service, &self.workflows.secrets, &self.workflows.run_store, &self.state).await;
        self.agent_profile.stop().await;
        self.local.close().await?;
        self.remote.close().await?;
        fs::rm(&self.root, RmOptions::RECURSIVE_FORCE).await
    }
}

struct Quiet;
impl ProfileLogger for Quiet {
    fn info(&self, _message: &str) {}
    fn warn(&self, _message: &str) {}
}

/// The daemon as its transport checks it.
struct ScenarioIdentity;
impl DaemonMcpIdentity for ScenarioIdentity {
    fn verify_bearer(&self, token: &str) -> bool {
        token == DAEMON_BEARER
    }
    fn http_port(&self) -> Option<i64> {
        Some(DAEMON_PORT)
    }
    fn public_origins(&self) -> Vec<String> {
        Vec::new()
    }
    fn env(&self, _name: &str) -> Option<String> {
        None
    }
}

fn provider_snapshot(agent: ScenarioAgent) -> Value {
    json!({
        "id": agent, "refIds": [agent], "installed": true, "version": "1.0.0", "status": "ready", "auth": { "status": "authenticated" },
        "checkedAt": CREATED_AT, "slashCommands": [], "skills": [], "models": provider_models(agent),
        "capabilities": {
            "showPlanModeToggle": agent != ScenarioAgent::Codex, "supportsConversationRollback": true, "reportsContextWindow": agent == ScenarioAgent::Claude,
        },
    })
}

fn git_account(id: &str, label: &str, login: &str) -> Value {
    json!({
        "id": id, "label": label, "provider": "github", "login": login, "githubLogin": login, "host": "github.com", "gitName": label,
        "gitEmail": format!("{login}@example.com"), "publicKey": "ssh-ed25519 AAAA",
    })
}

/// The workspace and git-account listings (the daemon reads them from workspaces.json and accounts.json).
struct Listings {
    seed: Rc<WorkspaceSeed>,
    workspaces_dir: String,
}
impl Listings {
    fn accounts() -> [Value; 2] {
        [git_account("acct-jasper", "JasperDev (GitHub)", "jasperdev"), git_account("acct-acme", "Acme Bot (GitHub)", "acme-bot")]
    }
    fn workspaces(&self) -> Value {
        let accounts = Self::accounts();
        let row = |(name, projects): (&String, &Vec<String>)| {
            let id = self.seed.git_accounts.get(name);
            let account = accounts.iter().find(|row| id.is_some_and(|id| row["id"] == **id));
            json!({
                "name": name, "path": join(&[&self.workspaces_dir, name]), "projectCount": projects.len(), "gitAccountId": id,
                "gitAccount": account.map(|account| json!({ "label": account["label"], "login": account["login"], "provider": account["provider"] })),
                "isArchived": false,
            })
        };
        self.seed.projects.iter().map(row).collect()
    }
    fn projects(&self, workspace: &str) -> Option<Value> {
        let row = |name: &String| {
            json!({
                "name": name, "workspace": workspace, "path": join(&[&self.workspaces_dir, workspace, name]),
                "repoId": format!("github.com/jaspersito/{}", rt::re!(r"-\d+$").replace(name, "")),
            })
        };
        Some(self.seed.projects.get(workspace)?.iter().map(row).collect())
    }
}

/// What both apps' routes answer from: TS `registerShared`'s closure.
struct Shared {
    host: Rc<FakeHost>,
    lineage: Rc<LineageService>,
    runtime: Rc<AgentToolsRuntime>,
    workspaces: Rc<Listings>,
    quota: Rc<RefCell<UsageResponse>>,
    agent_accounts: Rc<RefCell<AgentAccountsResponse>>,
    usage_tokens: Rc<UsageTokensScanner>,
    chat_thread_usage: Rc<ChatThreadUsageScanner>,
    saved_prompts: Rc<SavedPromptsService>,
    workflows: ScenarioWorkflows,
    catalog_ref: Rc<RefCell<Option<Rc<dyn ValidationCatalog>>>>,
    agent_profile: Rc<AgentProfileService>,
    session_profiles: Rc<SessionProfileService>,
    imports_dir: String,
    detector: Rc<DaemonMcpDetector>,
}
impl Shared {
    fn is_chat_session(&self) -> Rc<dyn Fn(&str) -> bool> {
        let host = self.host.clone();
        Rc::new(move |id| host.tabs.borrow().contains_key(id))
    }

    fn register(&self, app: &Fastify, mode: DaemonMcpRoutesMode) {
        register_principal_hook(app);
        if mode == DaemonMcpRoutesMode::Remote {
            register_remote_field_stripping(app);
        }
        register_lineage_routes(
            app,
            LineageRouteDeps {
                lineage: {
                    let lineage = self.lineage.clone();
                    Rc::new(move || Some(lineage.clone()))
                },
                is_chat_session: self.is_chat_session(),
                fork: Rc::new(|_, _| {
                    Box::pin(async { Err(Error::new("Forks are not part of these scenarios.").with_code("FORK_UNAVAILABLE")) })
                }),
            },
        );
        register_agent_tools_runtime_routes(app, &self.runtime);
        self.host.register(
            app,
            FakeHostDeps {
                providers: Rc::new(|| json!({ "hostInstanceId": "scenario-host", "providers": AGENTS.map(provider_snapshot) })),
                closed: {
                    let runtime = self.runtime.clone();
                    Rc::new(move |id| runtime.thread_closed(id))
                },
            },
        );
        self.register_listings(app);
        let references = {
            let service = self.workflows.service.clone();
            Rc::new(move || Some(service.references.clone()))
        };
        register_saved_prompt_routes(
            app,
            SavedPromptRoutesDeps {
                service: self.saved_prompts.clone(),
                workflow_references: Some(references.clone()),
                workspaces_dir: Some({
                    let dir = self.workspaces.workspaces_dir.clone();
                    Rc::new(move || dir.clone())
                }),
            },
        );
        register_workflow_routes(
            app,
            WorkflowRouteDeps {
                service: self.workflows.service.clone(),
                secrets: self.workflows.secrets.clone(),
                run_store: self.workflows.run_store.clone(),
                engine: {
                    let daemon = self.workflows.daemon.clone();
                    Rc::new(move || Some(daemon.runtime.engine.clone()))
                },
                saved_prompt_ids: {
                    let saved_prompts = self.saved_prompts.clone();
                    Rc::new(move || saved_prompts.all_ids())
                },
                project_path_filter: None,
                projects: None,
                agent_catalog_ready: Some({
                    let catalog_ref = self.catalog_ref.clone();
                    Rc::new(move || {
                        let catalog = catalog_ref.borrow().clone();
                        Box::pin(async move {
                            if let Some(catalog) = catalog {
                                catalog.ready().await;
                            }
                        })
                    })
                }),
            },
        );
        register_agent_profile_routes(app, AgentProfileRouteDeps::new(self.agent_profile.clone(), self.imports_dir.clone()));
        register_session_profile_routes(
            app,
            SessionProfileRouteDeps {
                service: self.session_profiles.clone(),
                imports_dir: self.imports_dir.clone(),
                workflow_references: Some(references),
            },
        );
        register_daemon_mcp_servers_routes(
            app,
            DaemonMcpServersRoutesDeps {
                detector: self.detector.clone(),
                mode,
                current: Some({
                    let agent_profile = self.agent_profile.clone();
                    Rc::new(move |agent, id| {
                        let agent_profile = agent_profile.clone();
                        Box::pin(async move { agent_profile.mcp_candidate(agent, &id).await })
                    })
                }),
            },
        );
    }

    fn register_listings(&self, app: &Fastify) {
        app.get("/api/registry", |_, _| async {
            let agents = AGENTS.map(|id| {
                json!({ "id": id, "kind": "agent", "name": agent_name(id), "bin": [id], "enabled": true, "installState": "idle", "chat": { "adapter": id } })
            });
            Ok(json!({ "shells": [], "ides": [], "fileExplorers": [], "browsers": [], "agents": agents }))
        });
        let agent_accounts = self.agent_accounts.clone();
        app.get("/api/agent-accounts", move |_, _| {
            let answer = Payload::json(&*agent_accounts.borrow());
            async move { Ok(answer) }
        });
        app.get("/api/accounts", |_, _| async { Ok(json!(Listings::accounts())) });
        let listings = self.workspaces.clone();
        app.get("/api/workspaces", move |_, _| {
            let answer = listings.workspaces();
            async move { Ok(answer) }
        });
        let listings = self.workspaces.clone();
        app.get("/api/workspaces/:workspace/projects", move |request, reply| {
            let answer = match listings.projects(request.param("workspace")) {
                Some(projects) => Ok(Payload::Json(projects)),
                None => reply.code(404).send(()),
            };
            async move { answer }
        });
        app.get("/api/projects/recent", |_, _| async { Ok(json!([])) });
        let quota = self.quota.clone();
        app.get("/api/usage", move |_, _| {
            let answer = Payload::json(&*quota.borrow());
            async move { Ok(answer) }
        });
        let usage_tokens = self.usage_tokens.clone();
        app.get("/api/usage/tokens", move |request, _| {
            let usage_tokens = usage_tokens.clone();
            async move { Ok(Payload::json(&usage_tokens.snapshot(request.query_str("refresh").as_deref() == Some("1")).await?)) }
        });
        let chat_thread_usage = self.chat_thread_usage.clone();
        app.get("/api/usage/chat-threads", move |request, reply| {
            let chat_thread_usage = chat_thread_usage.clone();
            async move {
                match request.query_str("agent").as_deref() {
                    Some(agent @ ("grok" | "opencode")) => Ok(Payload::json(&chat_thread_usage.snapshot(agent).await)),
                    _ => reply.code(400).send(json!({ "code": "INVALID_REQUEST", "message": "agent must be grok or opencode." })),
                }
            }
        });
    }
}

/// A world over a temp directory, started.
pub async fn scenario_world(seed: WorkspaceSeed) -> Result<Rc<ScenarioWorld>> {
    let root = fs::realpath(&fs::mkdtemp(&join(&[&os::tmpdir(), "umcp-scenarios-"])).await?).await?;
    let workspaces_dir = join(&[&root, "workspaces"]);
    let appdir = join(&[&root, "appdir"]);
    let home = join(&[&root, "home"]);
    fs::mkdir(&join(&[&appdir, "daemon"]), MkdirOptions::RECURSIVE).await?;
    fs::mkdir(&join(&[&appdir, "tmp"]), MkdirOptions::RECURSIVE).await?;
    for (workspace, projects) in &seed.projects {
        for project in projects {
            fs::mkdir(&join(&[&workspaces_dir, workspace, project]), MkdirOptions::RECURSIVE).await?;
        }
    }
    let homes = AgentHomes {
        home: home.clone(),
        claude_dir: join(&[&home, ".claude"]),
        claude_json: join(&[&home, ".claude.json"]),
        codex_home: join(&[&home, ".codex"]),
        grok_home: join(&[&home, ".grok"]),
        opencode_dir: join(&[&home, ".config", "opencode"]),
        agents_skills_dir: join(&[&home, ".agents", "skills"]),
    };
    fs::mkdir(&homes.claude_dir, MkdirOptions::RECURSIVE).await?;
    let the_workspaces_dir: Rc<dyn Fn() -> String> = {
        let dir = workspaces_dir.clone();
        Rc::new(move || dir.clone())
    };

    // The bus, as the daemon's broadcaster; every event kept in order (the secrets scenario reads them all).
    let broadcaster = Rc::new(Broadcaster::new());
    let events: Rc<RefCell<Vec<EventMessage>>> = Rc::default();
    broadcaster.add(sink({
        let events = events.clone();
        move |data| {
            let event = js::parse_as(data)?;
            events.borrow_mut().push(event);
            Ok(())
        }
    }));

    // Cards: every `opened` payload on the bus, handed out in order.
    let cards = Rc::new(CardWatch::default());
    broadcaster.add(sink({
        let cards = cards.clone();
        move |data| {
            let event: EventMessage = js::parse_as(data)?;
            if event.r#type != TOOL_APPROVAL_EVENT_TYPE {
                return Ok(());
            }
            let payload: AgentChatToolApprovalEventPayload = js::from_value(event.payload)?;
            if let Some(card) = payload.opened {
                cards.card_opened(card);
            }
            Ok(())
        }
    }));

    let host = FakeHost::new({
        let broadcaster = broadcaster.clone();
        Rc::new(move |r#type, payload| broadcaster.publish("sessions", r#type, payload))
    });
    let local = Fastify::new(FastifyOptions::default());
    let remote = Fastify::new(FastifyOptions::default());
    // Both clients are made once their app is ready; what asks for one before finds none.
    let internal_ref: Rc<RefCell<Option<Rc<InjectDaemonApi>>>> = Rc::default();
    let internal: Rc<dyn Fn() -> Option<Rc<dyn DaemonApi>>> = {
        let internal_ref = internal_ref.clone();
        Rc::new(move || internal_ref.borrow().clone().map(|api| api as Rc<dyn DaemonApi>))
    };

    // Agent tools: cards and grants (the daemon's own wiring).
    let runtime = create_agent_tools_runtime(AgentToolsRuntimeDeps {
        base_dir: appdir.clone(),
        publish: {
            let broadcaster = broadcaster.clone();
            Rc::new(move |channel, r#type, payload| broadcaster.publish(channel, r#type, payload))
        },
        on_approvals_changed: Rc::new(|_| ()),
        tab: {
            let host = host.clone();
            Rc::new(move |id| host.tab(id).as_ref().map(AgentToolsTab::from))
        },
        agent_of: {
            let host = host.clone();
            Rc::new(move |id| host.tab(id).map(|tab| tab.ref_id))
        },
        api: internal.clone(),
        project_exists: Some(Rc::new(fs::sync::exists)),
        logger: Some(silent()),
        clock: None,
        // A card the test never answers ends in a minute, not the production 30: no scenario can hang.
        timeout_ms: Some(60_000),
    });
    runtime.load().await;
    let disconnect_executor = connect_executor(&runtime, &executor_ports());

    // Lineage queue and reply router; they share one counter for their ids.
    let n = Rc::new(Cell::new(0_i64));
    let next_id = |prefix: &'static str| -> Rc<dyn Fn() -> String> {
        let n = n.clone();
        Rc::new(move || {
            n.set(n.get() + 1);
            format!("{prefix}-{}", n.get())
        })
    };
    let lineage = LineageService::new(LineageServiceOptions {
        recheck_ms: Some(0),
        new_id: Some(next_id("m")),
        set_pending_merges: Some({
            let host = host.clone();
            Rc::new(move |session_id, merges| {
                if let Some(tab) = host.tabs.borrow_mut().get_mut(session_id) {
                    tab.pending_merges = Some(merges).filter(|merges| !merges.is_empty());
                }
            })
        }),
        logger: Some(silent()),
        ..LineageServiceOptions::new(host.clone(), agent_chat_merge_outbox_file(&appdir))
    });
    lineage.load().await;
    let router = ReplyRouter::new(ReplyRouterOptions {
        recheck_ms: Some(0),
        new_id: Some(next_id("r")),
        logger: Some(silent()),
        ..ReplyRouterOptions::new(agent_chat_reply_outbox_file(&appdir), host.clone(), lineage.clone())
    });
    router.load().await;
    lineage.set_delivery_listener(router.clone());

    // Saved prompts and workflows (the engine as the daemon wires it).
    let saved_prompts = SavedPromptsService::new(SavedPromptsServiceOptions {
        file: saved_prompts_path(&appdir),
        workspaces_dir: the_workspaces_dir.clone(),
        fs_root: the_workspaces_dir.clone(),
        git: None,
        logger: Some(silent()),
    });
    saved_prompts.load().await;
    let secrets = WorkflowSecretsService::new(WorkflowSecretsServiceOptions { file: workflow_secrets_path(&appdir), logger: Some(silent()) });
    secrets.load().await;
    let catalog_ref: Rc<RefCell<Option<Rc<dyn ValidationCatalog>>>> = Rc::default();
    // Agent Profiles: the real store, service and routes; the live ids as the daemon feeds workflow validation.
    let session_profiles = SessionProfileService::new(SessionProfileServiceOptions::new(SessionProfileStore::new(SessionProfileStoreOptions {
        appdir: appdir.clone(),
        ..Default::default()
    })));
    session_profiles.init().await?;
    let session_profile_names = Rc::new(SessionProfileNames::new());
    session_profile_names.track(session_profiles.clone()).await;
    host.profiles.replace(Some(Rc::new(FakeHostProfiles {
        exists: {
            let session_profiles = session_profiles.clone();
            Rc::new(move |profile_id| {
                let (session_profiles, profile_id) = (session_profiles.clone(), profile_id.to_owned());
                Box::pin(async move { session_profiles.get(&profile_id).await.is_ok() })
            })
        },
        not_ready: RefCell::default(),
    })));
    let service = WorkflowService::new(WorkflowServiceOptions {
        file: workflows_path(&appdir),
        logger: Some(silent()),
        secret_names: Some({
            let secrets = secrets.clone();
            Rc::new(move |workflow_id| secrets.names(workflow_id))
        }),
        saved_prompt_ids: Some({
            let saved_prompts = saved_prompts.clone();
            Rc::new(move || saved_prompts.all_ids())
        }),
        session_profile_ids: Some(Rc::new(move || session_profile_names.live_ids())),
        // Late-bound as in the daemon: the workflow daemon below owns the catalogue.
        agent_catalog: Some({
            let catalog_ref = catalog_ref.clone();
            Rc::new(move || {
                let catalog = catalog_ref.borrow().clone();
                catalog.and_then(|catalog| catalog.current())
            })
        }),
    });
    service.load().await?;
    let run_store = FileRunStore::new(RunStoreOptions { dir: workflow_runs_dir(&appdir), logger: Some(silent()) });
    run_store.init().await;
    let state = WorkflowStateStore::new(WorkflowStateStoreOptions { path: workflow_state_path(&appdir), logger: Some(silent()) });
    state.load().await;
    let seed = Rc::new(seed);
    let daemon = create_workflow_daemon(WorkflowDaemonDeps {
        service: service.clone(),
        secrets: secrets.clone(),
        run_store: run_store.clone(),
        state: state.clone(),
        broadcaster: broadcaster.clone(),
        usage: Rc::new(NoUsage),
        accounts: Rc::new(NoAccounts),
        git: GitService::new(),
        git_remote: FakeGitRemote::new(),
        read_workspace_meta: {
            let seed = seed.clone();
            Rc::new(move |workspace| {
                let account = seed.git_accounts.get(&*workspace).filter(|account| !account.is_empty()).cloned();
                let meta = account.map(|account| WorkspaceMeta { name: workspace.to_string(), git_account_id: Some(account), ..Default::default() });
                Box::pin(async move { Ok(meta) })
            })
        },
        saved_prompts: {
            let saved_prompts = saved_prompts.clone();
            Rc::new(move |id| saved_prompts.get(id).map(|prompt| SavedPromptBody { body: prompt.body, title: prompt.title }))
        },
        workspaces_dir: the_workspaces_dir.clone(),
        fs_root: the_workspaces_dir.clone(),
        appdir_tmp: Some(join(&[&appdir, "tmp"])),
        box_sandbox: None,
        push: None,
        logger: silent_logger(),
    });
    catalog_ref.replace(Some(daemon.validation_catalog.clone()));
    publish_workflow_events(WorkflowEventsInput {
        service: &service,
        secrets: Some(&secrets),
        broadcaster: daemon.events.clone(),
        summarize: {
            let daemon = daemon.clone();
            Rc::new(move |workflow| Ok(daemon.summarize(workflow)))
        },
    });

    // The agent profile (Claude in a temp home).
    let backups = Rc::new(ProfileBackups::new(ProfileBackupsOptions { dir: agent_profile_backups_dir(&appdir), now: None }));
    let stash = Rc::new(ProfileStash::new(ProfileStashOptions { dir: agent_profile_stash_dir(&appdir), now: None, logger: None }));
    let claude_profile: Rc<dyn ProfileAdapter> = Rc::new(ClaudeProfileAdapter::new(
        ProfileAdapterContext {
            homes: homes.clone(),
            appdir: appdir.clone(),
            bin: Some("/unused/claude".to_owned()),
            account_homes: Rc::new(|| Box::pin(async { Ok(Vec::new()) })),
            logger: Rc::new(Quiet),
            now: Rc::new(Date::now),
        },
        ClaudeProfileAdapterDeps::new(backups, stash),
    ));
    let agent_profile = AgentProfileService::new(AgentProfileServiceOptions {
        homes: Some(homes.clone()),
        logger: Some(silent()),
        ..AgentProfileServiceOptions::new(
            IndexMap::from([(AgentProfileAgentId::Claude, claude_profile)]),
            Rc::new(|agent| AgentInstallInfo { installed: agent == AgentProfileAgentId::Claude, version: None }),
            create_profile_converter(ProfileConverterOptions { temp_root: agent_profile_imports_dir(&appdir) }),
        )
    });

    // Daemon-pointing MCP servers: the daemon's bearer and port as the transport checks them.
    let detector = Rc::new(DaemonMcpDetector::new(
        Rc::new(ScenarioIdentity),
        DaemonMcpSources {
            homes: homes.clone(),
            account_homes: Rc::new(|_| Box::pin(async { Ok(Vec::new()) })),
            projects: {
                let dir = workspaces_dir.clone();
                Rc::new(move || {
                    let dir = dir.clone();
                    Box::pin(async move { Ok(list_project_dirs(&dir).await) })
                })
            },
            workspaces_root: the_workspaces_dir.clone(),
            logger: Some(silent()),
        },
    ));

    // The chat manifest and its pushes; the fake host applies every push live.
    let refresher = SessionToolsRefresher::new(SessionToolsRefreshDeps {
        thread: {
            let host = host.clone();
            Rc::new(move |id| {
                let tab = host.tab(id)?;
                let canonical = if tab.project_path.is_empty() { String::new() } else { canonical_project_path(&tab.project_path) };
                Some(SessionToolsRefreshThread {
                    canonical_project_path: Some(canonical),
                    ..SessionToolsRefreshThread::new(AgentAdapterId::from_name(&tab.ref_id)?, "system", tab.project_path)
                })
            })
        },
        open_threads: {
            let host = host.clone();
            Rc::new(move || host.tabs.borrow().keys().cloned().collect())
        },
        catalog: Rc::new(|| catalog_for(Audience::Chat)),
        boxes_available: None,
        devices_available: None,
        images_available: None,
        machines_available: None,
        tailnet_available: None,
        secrets_available: None,
        knowledge_for_session: None,
        api: internal.clone(),
        push_to_host: {
            let host = host.clone();
            Rc::new(move |thread_id, manifest| {
                host.pushes.borrow_mut().push(FakePush { thread_id, tools: manifest.tools, deny: manifest.deny });
                Box::pin(async { Ok(Some(SessionToolsRefreshResponse { applied: SessionToolsRefreshApplied::Live })) })
            })
        },
        now: None,
        pointing_read_timeout_ms: None,
        sessions_read_timeout_ms: None,
        knowledge_info_timeout_ms: None,
        logger: Some(silent()),
    });

    // Token usage (the Cost tab's scanner over this world's home) and the quota snapshot.
    let usage_tokens = UsageTokensScanner::new(UsageTokensScannerOptions {
        userhome: home,
        cache_file: usage_tokens_cache_file(&appdir),
        now: Rc::new(now_ms),
        account_homes: None,
        on_scanned: None,
        read_chunk_bytes: None,
        logger: None,
    });
    usage_tokens.init().await;
    // Grok's and OpenCode's usage from this world's chat logs (the daemon's own scanner and route).
    let chat_thread_usage = ChatThreadUsageScanner::new(ChatThreadUsageScannerOptions {
        threads_dir: agent_chat_threads_dir(&appdir),
        max_line_bytes: None,
        chunk_bytes: None,
        agents: vec!["grok".to_owned(), "opencode".to_owned()],
        now: Rc::new(now_ms),
        logger: None,
    });
    let shared = Shared {
        host: host.clone(),
        lineage: lineage.clone(),
        runtime: runtime.clone(),
        workspaces: Rc::new(Listings { seed, workspaces_dir: workspaces_dir.clone() }),
        quota: Rc::default(),
        agent_accounts: Rc::default(),
        usage_tokens: usage_tokens.clone(),
        chat_thread_usage,
        saved_prompts: saved_prompts.clone(),
        workflows: ScenarioWorkflows { service, run_store, secrets, daemon: daemon.clone() },
        catalog_ref,
        agent_profile: agent_profile.clone(),
        session_profiles: session_profiles.clone(),
        imports_dir: agent_profile_imports_dir(&appdir),
        detector,
    };

    shared.register(&local, DaemonMcpRoutesMode::Local);
    // Socket-only (the unix app alone).
    register_reply_subscription_routes(
        &local,
        ReplySubscriptionRouteDeps {
            replies: {
                let router = router.clone();
                Rc::new(move || Some(router.clone()))
            },
            is_chat_session: shared.is_chat_session(),
        },
    );
    let authorize_host = |authorization: Option<&str>| authorization == Some(HOST_BEARER);
    register_session_tools_manifest_route(
        &local,
        SessionToolsManifestRouteDeps { authorize_host: Rc::new(authorize_host), refresher: refresher.clone() },
    );
    register_session_tools_route(
        &local,
        SessionToolRouteDeps::new(
            authorize_host,
            {
                let host = host.clone();
                move |thread_id| {
                    let tab = host.tab(thread_id)?;
                    Some(SessionToolThread::new(tab.project_path, tab.cwd, AgentAdapterId::from_name(&tab.ref_id)?))
                }
            },
            move || internal(),
        ),
    );
    shared.register(&remote, DaemonMcpRoutesMode::Remote);
    let external_ref: Rc<RefCell<Option<Rc<InjectDaemonApi>>>> = Rc::default();
    register_mcp(
        &remote,
        McpDeps {
            create_api: {
                let external_ref = external_ref.clone();
                Rc::new(move |_| external_ref.borrow().clone().expect("the remote app answers once its client is made"))
            },
            credential_id: Some(Rc::new(|_| Some("cred_scenario".to_owned()))),
        },
    );
    // TS adds a preHandler here that marks `/mcp`'s consumed request destroyed: under `app.inject` the MCP SDK's Node listener would drain a body
    // light-my-request never ends. This port's transport is handed the parsed body and drains nothing.
    local.ready().await?;
    remote.ready().await?;
    let client = |app: &Fastify| {
        InjectDaemonApi::new(InjectDaemonApiOptions::new(
            app,
            broadcaster.clone(),
            LivePath::Fixed(workspaces_dir.clone()),
            LivePath::Fixed(workspaces_dir.clone()),
        ))
    };
    let internal_api = client(&local);
    internal_ref.replace(Some(internal_api.clone()));
    external_ref.replace(Some(client(&remote)));

    lineage.attach_api(internal_api.clone());
    router.when_ready().await;
    daemon.start(internal_api.clone()).await?;

    Ok(Rc::new(ScenarioWorld {
        root,
        workspaces_dir,
        appdir,
        homes,
        host,
        local,
        remote,
        internal_api,
        runtime,
        saved_prompts,
        workflows: shared.workflows,
        agent_profile,
        session_profiles,
        lineage,
        router,
        refresher,
        usage_tokens,
        quota: shared.quota,
        agent_accounts: shared.agent_accounts,
        events,
        cards,
        state,
        disconnect_executor,
        calls: Cell::new(0),
        rpc: Cell::new(0),
        closed: Cell::new(false),
    }))
}

/// A file under the world's home, its directories made.
pub async fn write_home_file(path: &str, text: &str) -> Result<()> {
    fs::mkdir(&dirname(path), MkdirOptions::RECURSIVE).await?;
    fs::write_file(path, text).await
}

/// A tool result's structured content; null when it has none. Indexing it answers null for a missing field.
pub fn out(result: &CallToolResult) -> Value {
    result.structured_content.clone().map_or(Value::Null, Value::Object)
}

#[cfg(test)]
#[path = "scenario_world_test.rs"]
mod scenario_world_test;
