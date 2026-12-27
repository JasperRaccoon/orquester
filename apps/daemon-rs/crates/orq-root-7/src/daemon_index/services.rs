//! The daemon's shared services: one instance of each behind both transports, and the ports the route tests stub.
//!
//! TS casts partial object literals to `Services`; here every field is optional and the services the tests stub are traits. A port's
//! methods default to what a missing one does in TS: a `TypeError` where the caller can answer an error, nothing otherwise.
use async_trait::async_trait;
use orq_agent_chat_1::agent_chat::delegates::DelegateStopCascade;
use orq_agent_chat_2::agent_chat::secret_requests::SecretRequestRegistry;
use orq_agent_chat_3::agent_chat::idle_compaction::ChatIdleCompaction;
use orq_agent_chat_3::agent_chat::limit_recovery::ChatLimitRecovery;
use orq_agent_chat_3::agent_chat::proxy_routes::AgentChatRouteDeps;
use orq_agent_chat_5::agent_chat::service::{AgentChatService, CreateAgentChatRequest, SessionToolThread};
use orq_agent_chat_6::agent_chat::lineage_routes::LineageRouteService;
use orq_agent_chat_6::agent_chat::scheduled_prompts::ChatScheduledPrompts;
use orq_agent_host_support_1::agent_host::host_protocol::ThreadLaunchProfileResponse;
use orq_agent_profile_2::agent_profile::daemon_mcp::McpCandidate;
use orq_agent_profile_2::agent_profile::routes::{AgentProfilePreviewReads, AgentProfileRouteService};
use orq_agent_profile_2::agent_profile::service::AgentProfileService;
use orq_api_5::api_pkg::{
    AccountSummary, AccountTestResult, AgentAccount, AgentAccountsResponse, AgentProfileAgentId, BrowserKeyKind, BrowserNavAction,
    BrowserPointerButton, BrowserPointerKind, BrowserSummary, BrowserTouchKind, BrowserTouchPoint, BrowserViewportMode,
    ChatThreadUsageResponse, ClaudeOAuthLinkStatus, CreateAccountRequest, DesktopActionResponse, ForkSessionResponse, OpenResult, OwnerSummary,
    RegistryActionResult, RegistryEntry, RegistryResponse, RepoSummary, SessionSummary, SetAgentAccountDefaultsRequest, UsageResponse, UsageTokensResponse,
};
use orq_api_agent_chat_13::api_pkg::agent_chat::{AccountCommandBody, CommandReceiptResponse};
use orq_auth_1::agent_tools::approval_port::AgentToolsRuntime;
use orq_auth_1::auth::second_factor::SecondFactorStore;
use orq_auth_1::auth::sessions::AuthSessionStore;
use orq_auth_1::session_tools::session_tools_refresh::SessionToolsRefresher;
use orq_boxes_1::boxes::contracts::BoxRegistry;
use orq_boxes_lends_1::boxes::agent_ssh::AgentSsh;
use orq_boxes_lends_1::boxes::wiring::DaemonBoxes;
use orq_boxes_providers_1::boxes::temporary::TemporaryBoxTools;
use orq_boxes_service_2::boxes::service::BoxService;
use orq_boxes_service_2::self_update::service::SelfUpdateService;
use orq_config_3::config_pkg::TodoRecord;
use orq_contracts_1::mcp::daemon_api_contract::{DaemonApi, DesktopActionPort};
use orq_desktops_1::desktops::audio::{DesktopAudioSource, DesktopAudioSubscribe};
use orq_desktops_1::desktops::http_routes::DesktopRoutesService;
use orq_desktops_1::desktops::manager::DesktopManager;
use orq_desktops_1::desktops::voxl_streams::AcquireVoxl;
use orq_desktops_1::desktops::ws_routes::OpenVncStream;
use orq_devices_hosts_2::tailnet::service::TailnetService;
use orq_devices_hosts_4::devices::wiring::DaemonDevices;
use orq_github_links_1::github_links::service::GitHubLinkPreviews;
use orq_html_preview_1::gpt_image::service::GptImageService;
use orq_html_preview_1::plugins::plugins_service::PluginsService;
use orq_knowledge_1::knowledge::service::KnowledgeService;
use orq_machines_1::machines::wiring::DaemonMachines;
use orq_mcp_6::mcp::daemon_api::ChatUploads;
use orq_providers_1::providers::types::CreateRepoOpts;
use orq_repo_identities_1::repo_identities::service::RepoIdentitiesService;
use orq_root_1::subagent_cache_ttl::SubagentCacheTtlController;
use orq_root_1::usage_pricing_store::UsagePricingStore;
use orq_root_2::browsers::{BrowserManager, BrowserSink, DevtoolsEndpoint};
use orq_root_2::usage_chat_threads::ChatThreadUsageScanner;
use orq_root_2::usage_history::UsageHistory;
use orq_root_2::usage_records::UsageRecordSource;
use orq_root_2::usage_tokens::UsageTokensScanner;
use orq_root_3::broadcaster::{Broadcaster, Sink};
use orq_root_3::git::{GitService, GitWatcher};
use orq_root_3::recent_projects::RecentProjectsService;
use orq_root_3::saved_prompts::SavedPromptsService;
use orq_root_3::speech::engine::SpeechSessions;
use orq_root_4::agent_accounts::{AgentAccountsService, ImportAccountIdentity, ImportAccountInput};
use orq_root_4::claude_oauth_link::{ClaudeLinkStartResult, ClaudeLinkSubmitResult, ClaudeOAuthLinkService};
use orq_root_4::codex_device_auth::{CodexDeviceHandle, CodexDeviceTokens};
use orq_root_4::device_link::DeviceLinkService;
use orq_root_4::grok_device_auth::GrokDeviceTokens;
use orq_root_5::build_info::BuildInfo;
use orq_root_5::push::PushService;
use orq_root_5::todos::{TodoListManager, TodoPatch};
use orq_root_5::url_watcher::UrlWatcher;
use orq_root_5::usage::UsageService;
use orq_root_6::accounts::{AccountsService, CloneOptions, CloneResult, ClonedRepo, CreatedRepo};
use orq_root_6::registry::{RegistryActionStarted, RegistryService};
use orq_root_6::sessions::ISessionManager;
use orq_secret_files_2::secret_files::service::SecretFilesService;
use orq_secrets_1::secrets::wiring::DaemonSecrets;
use orq_session_profiles_3::session_profiles::lifecycle::SessionProfileLifecycle;
use orq_session_profiles_3::session_profiles::service::SessionProfileService;
use orq_storage_1::storage::guard::StorageGuard;
use orq_storage_1::storage::scan_service::StorageScanService;
use orq_workflows_1::workflows::contracts::{ProjectOps, WorkflowEngine};
use orq_workflows_1::workflows::reference_index::WorkflowReferenceIndex;
use orq_workflows_2::workflows::run_store::FileRunStore;
use orq_workflows_2::workflows::secrets::WorkflowSecretsService;
use orq_workflows_2::workflows::service::WorkflowService;
use orq_workflows_2::workflows::state_store::WorkflowStateStore;
use rt::abort::AbortSignal;
use rt::console::Logger;
use rt::events::Subscription;
use rt::json::Value;
use rt::{Error, LocalBoxFuture, Promise, Result};
use std::cell::RefCell;
use std::rc::Rc;

/// Restarts the HTTP transport.
pub type ReloadHttp = Rc<dyn Fn() -> LocalBoxFuture<'static, ()>>;

/// Host storage: the scan service and the action guard.
#[derive(Clone)]
pub struct StorageServices {
    pub scans: Rc<StorageScanService>,
    pub guard: Rc<dyn StorageGuard>,
}

/// Everything the routes of both transports share. The `RefCell` fields are filled in after the rest exist and are read per request.
#[derive(Default)]
pub struct Services {
    /// The version and commit this daemon runs, read once at boot.
    pub build_info: Option<BuildInfo>,
    pub registry: Option<Rc<dyn RegistryRoutes>>,
    pub sessions: Option<Rc<dyn ISessionManager>>,
    /// The Grok and Codex accounts' device-code links (Settings → Accounts).
    pub grok_device_link: Option<Rc<DeviceLinkService<String, GrokDeviceTokens>>>,
    pub codex_device_link: Option<Rc<DeviceLinkService<CodexDeviceHandle, CodexDeviceTokens>>>,
    /// The Claude account's sign-in link (Settings → Accounts).
    pub claude_oauth_link: Option<Rc<dyn ClaudeSignIn>>,
    pub accounts: Option<Rc<dyn GitAccounts>>,
    pub git: Option<Rc<GitService>>,
    /// Refcounted per-project git status poller behind `project.git.changed`.
    pub git_watcher: Option<Rc<GitWatcher>>,
    pub todos: Option<Rc<dyn TodoLists>>,
    pub recent_projects: Option<Rc<RecentProjectsService>>,
    pub saved_prompts: Option<Rc<SavedPromptsService>>,
    /// A label and icon per git repo.
    pub repo_identities: Option<Rc<RepoIdentitiesService>>,
    /// GitHub link previews for the chat's link pills.
    pub github_links: Option<Rc<dyn GitHubLinkPreviews>>,
    /// Built-in plugins: plugins.json, the TypeScript engine install, the session preload.
    pub plugins: Option<Rc<PluginsService>>,
    /// The "Secret files" plugin's vaults and sync engine.
    pub secret_files: Option<Rc<SecretFilesService>>,
    /// Secrets management's named secrets and runs.
    pub secrets: Option<Rc<DaemonSecrets>>,
    /// The update check and the host updater's trigger.
    pub self_update: Option<Rc<SelfUpdateService>>,
    /// The Knowledge Graph plugin.
    pub knowledge: Option<Rc<KnowledgeService>>,
    /// The Ephemeral AI VMs box service.
    pub boxes: Option<Rc<BoxService>>,
    /// Each agent CLI's own global config: Settings → Agent config.
    pub agent_profile: Option<Rc<dyn AgentProfiles>>,
    /// Orquester-owned per-session Agent Profiles.
    pub session_profiles: Option<Rc<SessionProfileService>>,
    /// Agent Profiles' prepared dirs.
    pub session_profile_lifecycle: Option<Rc<SessionProfileLifecycle>>,
    /// Automated workflow definitions.
    pub workflows: Option<Rc<WorkflowService>>,
    /// The reference index the saved-prompt and Agent Profile routes read, per request. `None`: that of `workflows` (route tests stub
    /// the index without a workflow store).
    pub workflow_references: Option<Rc<dyn Fn() -> Rc<WorkflowReferenceIndex>>>,
    /// Workflow secrets: names out, values only to the engine.
    pub workflow_secrets: Option<Rc<WorkflowSecretsService>>,
    /// Workflow runs on disk.
    pub workflow_runs: Option<Rc<FileRunStore>>,
    /// Schedule/git cursors and account cooldowns; the engine and triggers own its contents.
    pub workflow_state: Option<Rc<WorkflowStateStore>>,
    /// The workflow engine, once `start_daemon` attached it.
    pub workflow_engine: RefCell<Option<Rc<dyn WorkflowEngine>>>,
    /// Temporary-project deletes for the workflow delete cascade when the engine cannot do them.
    pub workflow_projects: Option<Rc<dyn ProjectOps>>,
    /// Brings the workflow validation's agent catalogue up to date (bounded) before a write.
    pub workflow_catalog_ready: Option<Rc<dyn Fn() -> LocalBoxFuture<'static, ()>>>,
    /// The daemon's in-process, unauthenticated client of its own REST API, bound to the unix app; `None` until that app exists.
    pub internal_api: RefCell<Option<Rc<dyn DaemonApi>>>,
    /// Pending `request_secret` cards, memory only.
    pub secret_requests: Option<Rc<SecretRequestRegistry>>,
    /// Approval cards and their grants.
    pub agent_tools_runtime: RefCell<Option<Rc<AgentToolsRuntime>>>,
    /// The chat transport's manifests and manifest pushes.
    pub session_tools_refresher: RefCell<Option<Rc<SessionToolsRefresher>>>,
    /// Temporary boxes for agent chats.
    pub temporary_box_tools: RefCell<Option<Rc<TemporaryBoxTools>>>,
    /// The opt-in `Include` line follows `agents.sshConfigInclude`.
    pub agent_ssh: RefCell<Option<Rc<AgentSsh>>>,
    pub usage: Option<Rc<dyn UsageReadings>>,
    pub usage_tokens: Option<Rc<dyn UsageTokens>>,
    /// Per-day usage from Orquester's own chat logs, for agents without a transcript scanner (Grok, OpenCode).
    pub chat_thread_usage: Option<Rc<dyn ChatThreadUsage>>,
    /// The user's model prices.
    pub usage_pricing: Option<Rc<UsagePricingStore>>,
    /// The hourly usage ledger behind the Usage view.
    pub usage_history: Option<Rc<UsageHistory>>,
    /// The Claude subagent cache lifetime as it applies now.
    pub subagent_cache_ttl: Option<Rc<SubagentCacheTtlController>>,
    pub push: Option<Rc<PushService>>,
    pub broadcaster: Option<Rc<dyn EventBus>>,
    pub agent_accounts: Option<Rc<dyn AgentAccountHomes>>,
    pub browsers: Option<Rc<dyn BrowserTabs>>,
    pub desktops: Option<Rc<dyn DesktopTabs>>,
    /// Per-desktop Opus encoders behind /ws-desktop-audio.
    pub desktop_audio: Option<Rc<dyn DesktopAudioSubscribe>>,
    pub speech: Option<Rc<dyn SpeechSessions>>,
    pub url_watcher: Option<Rc<UrlWatcher>>,
    /// The supervised agent host, the chat tab records and the proxy routes.
    pub agent_chat: Option<Rc<dyn AgentChatRoutes>>,
    /// Parents, children and the merge-back queue.
    pub lineage: Option<Rc<dyn LineageRouteService>>,
    /// Usage-limit recovery of interactive chats.
    pub limit_recovery: Option<Rc<ChatLimitRecovery>>,
    /// Scheduled prompts of interactive chats.
    pub scheduled_prompts: Option<Rc<ChatScheduledPrompts>>,
    /// Idle Claude compaction.
    pub idle_compaction: Option<Rc<ChatIdleCompaction>>,
    /// The command routes report every accepted interrupt and stop to it.
    pub delegate_stops: Option<Rc<DelegateStopCascade>>,
    /// Restart the HTTP transport.
    pub reload_http: RefCell<Option<ReloadHttp>>,
    /// The remote transport's login sessions and API tokens. Absent: each app gets an empty in-memory store.
    pub auth_sessions: Option<Rc<AuthSessionStore>>,
    /// The login second factor. Absent: each app gets an in-memory store with the factor off.
    pub second_factor: Option<Rc<SecondFactorStore>>,
    /// Hears the auth routes' warnings (route tests read them). Absent: the console.
    pub auth_logger: Option<Rc<dyn Logger>>,
    /// Which paths live in a box project. Absent: every path is a host path. Read per request.
    pub box_registry: Option<Rc<dyn BoxRegistry>>,
    /// The rest of the box wiring (hub, sync, tooling, forwards, broker routes).
    pub box_wiring: Option<Rc<DaemonBoxes>>,
    /// Device simulators: the device service (while the plugin is on) and its routes.
    pub devices: Option<Rc<dyn DaemonDevices>>,
    /// The registry of tailnet and paired machines.
    pub machines: Option<Rc<DaemonMachines>>,
    pub gpt_image: Option<Rc<GptImageService>>,
    /// The daemon's tailnet HTTPS address, operator grant and previews.
    pub tailnet: Option<Rc<dyn TailnetService>>,
    pub storage: Option<StorageServices>,
}

/// `service`, or what reading `property` of an absent one throws in TS (a 500).
pub(super) fn present<T: Clone>(service: &Option<T>, property: &str) -> Result<T> {
    service.clone().ok_or_else(|| Error::type_error(format!("Cannot read properties of undefined (reading '{property}')")))
}

fn missing<T>(method: &str) -> Result<T> {
    Err(Error::type_error(format!("{method} is not a function")))
}

/// What the routes call of [`RegistryService`].
#[async_trait(?Send)]
pub trait RegistryRoutes {
    fn list(&self) -> RegistryResponse;
    fn get(&self, _id: &str) -> Option<RegistryEntry> {
        None
    }
    fn open_target(&self, _target_id: &str, _path: &str) -> Result<OpenResult> {
        missing("registry.openTarget")
    }
    fn install(&self, _id: &str) -> Result<RegistryActionStarted> {
        missing("registry.install")
    }
    fn update(&self, _id: &str) -> Result<RegistryActionStarted> {
        missing("registry.update")
    }
    async fn version(&self, _id: &str) -> Result<RegistryActionResult> {
        missing("registry.version")
    }
}

#[async_trait(?Send)]
impl RegistryRoutes for RegistryService {
    fn list(&self) -> RegistryResponse {
        Self::list(self)
    }
    fn get(&self, id: &str) -> Option<RegistryEntry> {
        Self::get(self, id)
    }
    fn open_target(&self, target_id: &str, path: &str) -> Result<OpenResult> {
        Ok(Self::open_target(self, target_id, path))
    }
    fn install(&self, id: &str) -> Result<RegistryActionStarted> {
        Ok(Self::install(self, id))
    }
    fn update(&self, id: &str) -> Result<RegistryActionStarted> {
        Ok(Self::update(self, id))
    }
    async fn version(&self, id: &str) -> Result<RegistryActionResult> {
        Ok(Self::version(self, id).await)
    }
}

/// What the routes call of [`AccountsService`] (git hosting accounts).
#[async_trait(?Send)]
pub trait GitAccounts {
    async fn list(&self) -> Result<Vec<AccountSummary>> {
        missing("accounts.list")
    }
    async fn add(&self, _req: CreateAccountRequest) -> Result<AccountSummary> {
        missing("accounts.add")
    }
    async fn remove(&self, _id: &str, _bound_workspaces: &[String]) -> Result<()> {
        missing("accounts.remove")
    }
    async fn test(&self, _id: &str) -> Result<AccountTestResult> {
        missing("accounts.test")
    }
    async fn set_token(&self, _id: &str, _token: &str, _token_expires_at: Option<&str>) -> Result<()> {
        missing("accounts.setToken")
    }
    async fn confirm_key(&self, _id: &str) -> Result<AccountSummary> {
        missing("accounts.confirmKey")
    }
    async fn list_repos(&self, _id: &str) -> Result<Vec<RepoSummary>> {
        missing("accounts.listRepos")
    }
    async fn list_owners(&self, _id: &str) -> Result<Vec<OwnerSummary>> {
        missing("accounts.listOwners")
    }
    async fn create_repo(&self, _id: &str, _opts: &CreateRepoOpts) -> Result<RepoSummary> {
        missing("accounts.createRepo")
    }
    async fn clone_from_input(
        &self,
        _account_id: &str,
        _input: &str,
        _dest_name: Option<&str>,
        _cwd: &str,
        _opts: &CloneOptions,
    ) -> Result<ClonedRepo> {
        missing("accounts.cloneFromInput")
    }
    async fn clone_created_repo(&self, _id: &str, _repo: &CreatedRepo, _dest_name: &str, _cwd: &str) -> Result<CloneResult> {
        missing("accounts.cloneCreatedRepo")
    }
    async fn bind_workspace(&self, _account_id: &str, _workspace_dir: &str) -> Result<()> {
        missing("services.accounts.bindWorkspace")
    }
    async fn unbind_workspace(&self, _workspace_dir: &str) {}
}

#[async_trait(?Send)]
impl GitAccounts for AccountsService {
    async fn list(&self) -> Result<Vec<AccountSummary>> {
        Self::list(self).await
    }
    async fn add(&self, req: CreateAccountRequest) -> Result<AccountSummary> {
        Self::add(self, req).await
    }
    async fn remove(&self, id: &str, bound_workspaces: &[String]) -> Result<()> {
        Self::remove(self, id, bound_workspaces).await
    }
    async fn test(&self, id: &str) -> Result<AccountTestResult> {
        Self::test(self, id).await
    }
    async fn set_token(&self, id: &str, token: &str, token_expires_at: Option<&str>) -> Result<()> {
        Self::set_token(self, id, token, token_expires_at).await
    }
    async fn confirm_key(&self, id: &str) -> Result<AccountSummary> {
        Self::confirm_key(self, id).await
    }
    async fn list_repos(&self, id: &str) -> Result<Vec<RepoSummary>> {
        Self::list_repos(self, id).await
    }
    async fn list_owners(&self, id: &str) -> Result<Vec<OwnerSummary>> {
        Self::list_owners(self, id).await
    }
    async fn create_repo(&self, id: &str, opts: &CreateRepoOpts) -> Result<RepoSummary> {
        Self::create_repo(self, id, opts).await
    }
    async fn clone_from_input(&self, account_id: &str, input: &str, dest_name: Option<&str>, cwd: &str, opts: &CloneOptions) -> Result<ClonedRepo> {
        Self::clone_from_input(self, account_id, input, dest_name, cwd, opts).await
    }
    async fn clone_created_repo(&self, id: &str, repo: &CreatedRepo, dest_name: &str, cwd: &str) -> Result<CloneResult> {
        Self::clone_created_repo(self, id, repo, dest_name, cwd).await
    }
    async fn bind_workspace(&self, account_id: &str, workspace_dir: &str) -> Result<()> {
        Self::bind_workspace(self, account_id, workspace_dir).await
    }
    async fn unbind_workspace(&self, workspace_dir: &str) {
        Self::unbind_workspace(self, workspace_dir).await;
    }
}

/// What the routes call of [`TodoListManager`].
#[async_trait(?Send)]
pub trait TodoLists {
    /// The manager itself, for the to-do toggle route (`register_todo_toggle_route`). `None`: that route is not mounted.
    fn manager(self: Rc<Self>) -> Option<Rc<TodoListManager>> {
        None
    }
    fn list(&self, _scope: &str, _ref_key: &str) -> Vec<TodoRecord> {
        Vec::new()
    }
    async fn create(self: Rc<Self>, _scope: &str, _ref_key: &str, _name: Option<&str>) -> Result<TodoRecord> {
        missing("todos.create")
    }
    async fn update(self: Rc<Self>, _id: &str, _patch: TodoPatch) -> Result<TodoRecord> {
        missing("todos.update")
    }
    async fn delete(self: Rc<Self>, _id: &str) -> Result<()> {
        missing("todos.delete")
    }
    async fn delete_by_project_path(self: Rc<Self>, _path: &str) {}
    async fn delete_by_workspace(self: Rc<Self>, _name: &str, _workspace_path: &str) {}
}

#[async_trait(?Send)]
impl TodoLists for TodoListManager {
    fn manager(self: Rc<Self>) -> Option<Rc<TodoListManager>> {
        Some(self)
    }
    fn list(&self, scope: &str, ref_key: &str) -> Vec<TodoRecord> {
        Self::list(self, scope, ref_key)
    }
    async fn create(self: Rc<Self>, scope: &str, ref_key: &str, name: Option<&str>) -> Result<TodoRecord> {
        Self::create(&self, scope, ref_key, name).await
    }
    async fn update(self: Rc<Self>, id: &str, patch: TodoPatch) -> Result<TodoRecord> {
        Self::update(&self, id, patch).await
    }
    async fn delete(self: Rc<Self>, id: &str) -> Result<()> {
        Self::delete(&self, id).await
    }
    async fn delete_by_project_path(self: Rc<Self>, path: &str) {
        Self::delete_by_project_path(&self, path).await;
    }
    async fn delete_by_workspace(self: Rc<Self>, name: &str, workspace_path: &str) {
        Self::delete_by_workspace(&self, name, workspace_path).await;
    }
}

/// What the routes call of [`UsageService`].
#[async_trait(?Send)]
pub trait UsageReadings {
    async fn snapshot(&self, force: bool) -> UsageResponse;
}

#[async_trait(?Send)]
impl UsageReadings for UsageService {
    async fn snapshot(&self, force: bool) -> UsageResponse {
        Self::snapshot(self, force).await
    }
}

/// What the routes call of [`UsageTokensScanner`]. The usage history reads its records.
#[async_trait(?Send)]
pub trait UsageTokens: UsageRecordSource {
    async fn snapshot(self: Rc<Self>, _force: bool) -> Result<UsageTokensResponse> {
        missing("usageTokens.snapshot")
    }
    fn recompute(self: Rc<Self>) -> Promise<Result<()>>;
    fn request_recompute(self: Rc<Self>);
}

#[async_trait(?Send)]
impl UsageTokens for UsageTokensScanner {
    async fn snapshot(self: Rc<Self>, force: bool) -> Result<UsageTokensResponse> {
        Self::snapshot(&self, force).await
    }
    fn recompute(self: Rc<Self>) -> Promise<Result<()>> {
        Self::recompute(&self)
    }
    fn request_recompute(self: Rc<Self>) {
        Self::request_recompute(&self);
    }
}

/// What the routes call of [`ChatThreadUsageScanner`]. The usage history reads its records.
#[async_trait(?Send)]
pub trait ChatThreadUsage: UsageRecordSource {
    async fn snapshot(self: Rc<Self>, _agent: &str) -> Result<ChatThreadUsageResponse> {
        missing("services.chatThreadUsage.snapshot")
    }
    fn refresh(self: Rc<Self>) -> Promise<()>;
}

#[async_trait(?Send)]
impl ChatThreadUsage for ChatThreadUsageScanner {
    async fn snapshot(self: Rc<Self>, agent: &str) -> Result<ChatThreadUsageResponse> {
        Ok(Self::snapshot(&self, agent).await)
    }
    fn refresh(self: Rc<Self>) -> Promise<()> {
        Self::refresh(&self)
    }
}

/// The event bus as the routes use it.
pub trait EventBus {
    /// The bus itself, for the MCP server's in-process client. A stub wraps one.
    fn broadcaster(self: Rc<Self>) -> Rc<Broadcaster>;
    fn add(&self, sink: Rc<dyn Sink>);
    fn remove(&self, sink: &Rc<dyn Sink>);
    fn publish(&self, channel: &str, r#type: &str, payload: Value);
}

impl EventBus for Broadcaster {
    fn broadcaster(self: Rc<Self>) -> Rc<Broadcaster> {
        self
    }
    fn add(&self, sink: Rc<dyn Sink>) {
        Self::add(self, sink);
    }
    fn remove(&self, sink: &Rc<dyn Sink>) {
        Self::remove(self, sink);
    }
    fn publish(&self, channel: &str, r#type: &str, payload: Value) {
        Self::publish(self, channel, r#type, payload);
    }
}

/// What the routes call of [`AgentAccountsService`] (managed agent accounts).
#[async_trait(?Send)]
pub trait AgentAccountHomes {
    fn list(&self) -> Result<AgentAccountsResponse> {
        missing("agentAccounts.list")
    }
    fn home_path(&self, _agent: &str, _id: &str) -> Result<String> {
        missing("agentAccounts.homePath")
    }
    async fn refresh_login_statuses(&self) {}
    async fn import_account(&self, _input: ImportAccountInput) -> Result<AgentAccount> {
        missing("agentAccounts.importAccount")
    }
    async fn remove_account(&self, _id: &str) -> Result<()> {
        missing("agentAccounts.removeAccount")
    }
    async fn set_defaults(&self, _patch: SetAgentAccountDefaultsRequest) -> Result<AgentAccountsResponse> {
        missing("agentAccounts.setDefaults")
    }
}

#[async_trait(?Send)]
impl AgentAccountHomes for AgentAccountsService {
    fn list(&self) -> Result<AgentAccountsResponse> {
        Ok(Self::list(self))
    }
    fn home_path(&self, agent: &str, id: &str) -> Result<String> {
        Ok(Self::home_path(self, agent, id))
    }
    async fn refresh_login_statuses(&self) {
        Self::refresh_login_statuses(self).await;
    }
    async fn import_account(&self, input: ImportAccountInput) -> Result<AgentAccount> {
        Self::import_account(self, input, ImportAccountIdentity::default()).await
    }
    async fn remove_account(&self, id: &str) -> Result<()> {
        Self::remove_account(self, id).await
    }
    async fn set_defaults(&self, patch: SetAgentAccountDefaultsRequest) -> Result<AgentAccountsResponse> {
        Self::set_defaults(self, patch).await
    }
}

/// What the routes call of [`ClaudeOAuthLinkService`].
#[async_trait(?Send)]
pub trait ClaudeSignIn {
    fn status(&self) -> Result<ClaudeOAuthLinkStatus> {
        missing("claudeOAuthLink.status")
    }
    fn start(&self) -> Result<ClaudeLinkStartResult> {
        missing("claudeOAuthLink.start")
    }
    async fn submit(&self, _code: &str) -> Result<ClaudeLinkSubmitResult> {
        missing("claudeOAuthLink.submit")
    }
    fn cancel(&self) -> Result<ClaudeOAuthLinkStatus> {
        missing("claudeOAuthLink.cancel")
    }
}

#[async_trait(?Send)]
impl ClaudeSignIn for ClaudeOAuthLinkService {
    fn status(&self) -> Result<ClaudeOAuthLinkStatus> {
        Ok(Self::status(self))
    }
    fn start(&self) -> Result<ClaudeLinkStartResult> {
        Ok(Self::start(self))
    }
    async fn submit(&self, code: &str) -> Result<ClaudeLinkSubmitResult> {
        Self::submit(self, code).await
    }
    fn cancel(&self) -> Result<ClaudeOAuthLinkStatus> {
        Ok(Self::cancel(self))
    }
}

/// What the routes call of [`BrowserManager`].
#[async_trait(?Send)]
pub trait BrowserTabs {
    fn list(&self, _project_path: Option<&str>) -> Vec<BrowserSummary> {
        Vec::new()
    }
    async fn create(self: Rc<Self>, _project_path: &str, _url: Option<&str>) -> Result<BrowserSummary> {
        missing("services.browsers.create")
    }
    async fn close(self: Rc<Self>, _id: &str) -> Result<()> {
        missing("services.browsers.close")
    }
    async fn close_for_project(self: Rc<Self>, _paths: &[&str]) -> Result<()> {
        missing("services.browsers.closeForProject")
    }
    async fn subscribe(self: Rc<Self>, _id: &str, _sink: Rc<dyn BrowserSink>) -> Result<Subscription> {
        missing("services.browsers.subscribe")
    }
    async fn navigate(self: Rc<Self>, _id: &str, _action: BrowserNavAction, _url: Option<&str>) -> Result<()> {
        missing("services.browsers.navigate")
    }
    async fn set_viewport(self: Rc<Self>, _id: &str, _mode: BrowserViewportMode) -> Result<()> {
        missing("services.browsers.setViewport")
    }
    async fn set_pick(self: Rc<Self>, _id: &str, _on: bool) -> Result<()> {
        missing("services.browsers.setPick")
    }
    #[allow(clippy::too_many_arguments)]
    fn dispatch_pointer(
        &self,
        _id: &str,
        _kind: BrowserPointerKind,
        _x: f64,
        _y: f64,
        _button: BrowserPointerButton,
        _modifiers: i64,
        _click_count: i64,
    ) {
    }
    fn dispatch_wheel(&self, _id: &str, _x: f64, _y: f64, _dx: f64, _dy: f64) {}
    #[allow(clippy::too_many_arguments)]
    fn dispatch_key(
        &self,
        _id: &str,
        _kind: BrowserKeyKind,
        _key: &str,
        _code: &str,
        _text: Option<&str>,
        _modifiers: i64,
        _key_code: Option<i64>,
    ) {
    }
    fn insert_text(&self, _id: &str, _text: &str) {}
    fn dispatch_touch(&self, _id: &str, _kind: BrowserTouchKind, _points: &[BrowserTouchPoint]) {}
    async fn devtools_port(&self, _id: &str) -> Result<i64> {
        missing("services.browsers.devtoolsPort")
    }
    async fn devtools_endpoint(self: Rc<Self>, _id: &str) -> Result<DevtoolsEndpoint> {
        missing("services.browsers.devtoolsEndpoint")
    }
}

#[async_trait(?Send)]
impl BrowserTabs for BrowserManager {
    fn list(&self, project_path: Option<&str>) -> Vec<BrowserSummary> {
        Self::list(self, project_path)
    }
    async fn create(self: Rc<Self>, project_path: &str, url: Option<&str>) -> Result<BrowserSummary> {
        Self::create(&self, project_path, url).await
    }
    async fn close(self: Rc<Self>, id: &str) -> Result<()> {
        Self::close(&self, id).await
    }
    async fn close_for_project(self: Rc<Self>, paths: &[&str]) -> Result<()> {
        Self::close_for_project(&self, paths).await
    }
    async fn subscribe(self: Rc<Self>, id: &str, sink: Rc<dyn BrowserSink>) -> Result<Subscription> {
        Self::subscribe(&self, id, sink).await
    }
    async fn navigate(self: Rc<Self>, id: &str, action: BrowserNavAction, url: Option<&str>) -> Result<()> {
        Self::navigate(&self, id, action, url).await
    }
    async fn set_viewport(self: Rc<Self>, id: &str, mode: BrowserViewportMode) -> Result<()> {
        Self::set_viewport(&self, id, mode).await
    }
    async fn set_pick(self: Rc<Self>, id: &str, on: bool) -> Result<()> {
        Self::set_pick(&self, id, on).await
    }
    fn dispatch_pointer(&self, id: &str, kind: BrowserPointerKind, x: f64, y: f64, button: BrowserPointerButton, modifiers: i64, click_count: i64) {
        Self::dispatch_pointer(self, id, kind, x, y, button, modifiers, click_count);
    }
    fn dispatch_wheel(&self, id: &str, x: f64, y: f64, dx: f64, dy: f64) {
        Self::dispatch_wheel(self, id, x, y, dx, dy);
    }
    fn dispatch_key(&self, id: &str, kind: BrowserKeyKind, key: &str, code: &str, text: Option<&str>, modifiers: i64, key_code: Option<i64>) {
        Self::dispatch_key(self, id, kind, key, code, text, modifiers, key_code);
    }
    fn insert_text(&self, id: &str, text: &str) {
        Self::insert_text(self, id, text);
    }
    fn dispatch_touch(&self, id: &str, kind: BrowserTouchKind, points: &[BrowserTouchPoint]) {
        Self::dispatch_touch(self, id, kind, points);
    }
    async fn devtools_port(&self, id: &str) -> Result<i64> {
        Self::devtools_port(self, id).await
    }
    async fn devtools_endpoint(self: Rc<Self>, id: &str) -> Result<DevtoolsEndpoint> {
        Self::devtools_endpoint(&self, id).await
    }
}

/// What the routes call of [`DesktopManager`] beside the desktop routes' own port.
#[async_trait(?Send)]
pub trait DesktopTabs: DesktopRoutesService {
    async fn close_for_project(&self, _path: &str) {}
    fn vnc_socket_path(&self, _id: &str) -> Option<String> {
        None
    }
    /// A VM desktop's RFB socket, reached through its box link.
    fn vnc_stream(&self, _id: &str) -> Option<OpenVncStream> {
        None
    }
    /// The desktop's voxl, started for its first viewer.
    fn voxl_upstream(&self, _id: &str) -> Option<AcquireVoxl> {
        None
    }
    fn audio_source(&self, _id: &str) -> Option<DesktopAudioSource> {
        None
    }
}

#[async_trait(?Send)]
impl DesktopTabs for DesktopManager {
    async fn close_for_project(&self, path: &str) {
        Self::close_for_project(self, path).await;
    }
    fn vnc_socket_path(&self, id: &str) -> Option<String> {
        Self::vnc_socket_path(self, id)
    }
    fn vnc_stream(&self, id: &str) -> Option<OpenVncStream> {
        Self::vnc_stream(self, id)
    }
    fn voxl_upstream(&self, id: &str) -> Option<AcquireVoxl> {
        Self::voxl_upstream(self, id)
    }
    fn audio_source(&self, id: &str) -> Option<DesktopAudioSource> {
        Self::audio_source(self, id)
    }
}

/// The desktops as `desktop_action` runs on them ([`DaemonApi`]'s in-process client).
pub(super) struct DesktopActions(pub Rc<dyn DesktopTabs>);

#[async_trait(?Send)]
impl DesktopActionPort for DesktopActions {
    async fn run_action(&self, desktop_id: &str, request: Value, signal: Option<AbortSignal>) -> Result<DesktopActionResponse> {
        self.0.run_action(desktop_id, &request, signal).await
    }
}

/// What the routes call of [`AgentProfileService`].
#[async_trait(?Send)]
pub trait AgentProfiles: AgentProfileRouteService {
    /// The approval-card reads. `None` (a stub's): their routes answer 503.
    fn previews(self: Rc<Self>) -> Option<Rc<dyn AgentProfilePreviewReads>> {
        None
    }
    /// The MCP server `id` as the daemon-pointing check reads it.
    async fn mcp_candidate(&self, _agent: AgentProfileAgentId, _id: &str) -> Result<Option<McpCandidate>> {
        missing("services.agentProfile.mcpCandidate")
    }
}

#[async_trait(?Send)]
impl AgentProfiles for AgentProfileService {
    fn previews(self: Rc<Self>) -> Option<Rc<dyn AgentProfilePreviewReads>> {
        Some(self)
    }
    async fn mcp_candidate(&self, agent: AgentProfileAgentId, id: &str) -> Result<Option<McpCandidate>> {
        Self::mcp_candidate(self, agent, id).await
    }
}

/// What the routes call of [`AgentChatService`] beside the uploads the MCP client shares.
#[async_trait(?Send)]
pub trait AgentChatRoutes: ChatUploads {
    /// What the chat proxy routes run on. `None` (a stub's): they are not mounted.
    fn route_deps(self: Rc<Self>) -> Option<AgentChatRouteDeps> {
        None
    }
    /// The agent host's pid, which the process kill refuses.
    fn protected_pids(&self) -> Result<Vec<i64>> {
        missing("services.agentChat?.protectedPids")
    }
    /// Whether an `authorization` header carries the agent host's own bearer.
    fn authorize_host_request(&self, _authorization: Option<&str>) -> bool {
        false
    }
    fn session_tool_thread(&self, _thread_id: &str) -> Option<SessionToolThread> {
        None
    }
    /// `chat.has(id)`.
    fn has_chat(&self, _id: &str) -> bool {
        false
    }
    /// `chat.get(id)`.
    fn chat_summary(&self, _id: &str) -> Option<SessionSummary> {
        None
    }
    async fn create_session(self: Rc<Self>, _req: CreateAgentChatRequest, _order: i64) -> Result<SessionSummary> {
        missing("services.agentChat.createSession")
    }
    /// `request`: a `ForkSessionRequest`, validated by the service.
    async fn fork_session(self: Rc<Self>, _parent_id: &str, _request: Value, _order: i64) -> Result<ForkSessionResponse> {
        missing("services.agentChat.forkSession")
    }
    async fn switch_account(self: Rc<Self>, _id: &str, _input: AccountCommandBody) -> Result<CommandReceiptResponse> {
        missing("agentChat.switchAccount")
    }
    async fn thread_launch_profile(
        self: Rc<Self>,
        _thread_id: &str,
        _profile_id: &str,
        _host_account_id: Option<&str>,
    ) -> Result<ThreadLaunchProfileResponse> {
        missing("agentChat.threadLaunchProfile")
    }
    /// Restart every idle OpenCode server (all pools).
    async fn recycle_idle_open_code_servers(&self) {}
}

#[async_trait(?Send)]
impl AgentChatRoutes for AgentChatService {
    fn route_deps(self: Rc<Self>) -> Option<AgentChatRouteDeps> {
        Some(Self::route_deps(&self))
    }
    fn protected_pids(&self) -> Result<Vec<i64>> {
        Ok(Self::protected_pids(self))
    }
    fn authorize_host_request(&self, authorization: Option<&str>) -> bool {
        Self::authorize_host_request(self, authorization)
    }
    fn session_tool_thread(&self, thread_id: &str) -> Option<SessionToolThread> {
        Self::session_tool_thread(self, thread_id)
    }
    fn has_chat(&self, id: &str) -> bool {
        self.chat.has(id)
    }
    fn chat_summary(&self, id: &str) -> Option<SessionSummary> {
        self.chat.get(id)
    }
    async fn create_session(self: Rc<Self>, req: CreateAgentChatRequest, order: i64) -> Result<SessionSummary> {
        Self::create_session(&self, req, order).await
    }
    async fn fork_session(self: Rc<Self>, parent_id: &str, request: Value, order: i64) -> Result<ForkSessionResponse> {
        Self::fork_session(&self, parent_id, request, order).await
    }
    async fn switch_account(self: Rc<Self>, id: &str, input: AccountCommandBody) -> Result<CommandReceiptResponse> {
        Self::switch_account(&self, id, input).await
    }
    async fn thread_launch_profile(
        self: Rc<Self>,
        thread_id: &str,
        profile_id: &str,
        host_account_id: Option<&str>,
    ) -> Result<ThreadLaunchProfileResponse> {
        Self::thread_launch_profile(&self, thread_id, profile_id, host_account_id).await
    }
    async fn recycle_idle_open_code_servers(&self) {
        Self::recycle_idle_open_code_servers(self, None).await;
    }
}
