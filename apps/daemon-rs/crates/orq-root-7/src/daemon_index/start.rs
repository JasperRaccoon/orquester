//! Boot and shutdown: every service built, started and stopped in order.
mod account_usage;
mod adapters;
mod http;
mod shutdown;

use super::config_files::{prepare_dirs, read_app_config_file, validate_transport_config, write_json_file};
use super::launch_env::{ClaudeLaunchOptions, build_agent_launch_env};
use super::server::{CreateServerOptions, ResolvedPaths, ServerMode, create_server};
use super::services::{DesktopActions, Services, StorageServices};
use super::uploads::{remove_session_uploads, sweep_orphan_uploads};
use super::web_assets::web_fallback_root;
use super::workspaces_meta::{list_projects, list_workspaces, read_workspaces_meta};
use account_usage::{AccountUsage, watch_transcripts};
use adapters::{AccountList, ChatTabs, ConsoleLog, LatestUsage, PendingCards, ServiceTmux};
use fastify::{LogStream, Payload, Reply};
use http::{HttpTransport, publish_daemon_stopping};
use indexmap::IndexSet;
use orq_agent_chat_1::agent_chat::delegates::{DelegateStopCascade, DelegateStopCascadeOptions};
use orq_agent_chat_1::agent_chat::lineage::{LineageService, LineageServiceOptions};
use orq_agent_chat_2::agent_chat::host_client::HostJsonInit;
use orq_agent_chat_2::agent_chat::secret_requests::{SecretRequestRegistry, SecretRequestRegistryOptions};
use orq_agent_chat_2::agent_chat::supervisor::contract::SupervisorTmux;
use orq_agent_chat_3::agent_chat::busy_switch::{BusySwitchNotice, BusySwitchOptions, ChatBusySwitch};
use orq_agent_chat_3::agent_chat::idle_compaction::{ChatIdleCompaction, IdleCompactionOptions};
use orq_agent_chat_3::agent_chat::limit_recovery::{ChatLimitRecovery, LimitRecoveryOptions, LimitRecoveryPrefs};
use orq_agent_chat_3::agent_chat::proxy_routes::{AgentChatRouteDeps, ProfileCatalog};
use orq_agent_chat_3::agent_chat::session_router::ChatAwareSessionManager;
use orq_agent_chat_5::agent_chat::service::{AgentChatService, AgentChatServiceOptions, ChatLaunchEnv, ChatSessionProfiles};
use orq_agent_chat_6::agent_chat::lineage_routes::{ReplySubscriptionRouteDeps, register_reply_subscription_routes};
use orq_agent_chat_6::agent_chat::replies::{ReplyRouter, ReplyRouterOptions};
use orq_agent_chat_6::agent_chat::scheduled_prompts::{ChatScheduledPrompts, ScheduledPromptsOptions};
use orq_agent_host_orchestration_1::registry_pkg::CHROMIUM_FAMILY_IDS;
use orq_agent_host_support_1::agent_host::host_protocol::{
    AppendThreadNoticeRequest, SESSION_TOOLS_REFRESH_TIMEOUT_MS, SessionToolsManifest, SessionToolsRefreshRequest, SessionToolsRefreshResponse,
    agent_host_routes,
};
use orq_agent_profile_1::agent_profile::convert::{ProfileConverterOptions, create_profile_converter};
use orq_agent_profile_1::agent_profile::import::{ImportTarget, ProfileImportStore, ProfileImportStoreOptions};
use orq_agent_profile_2::agent_profile::service::{
    AgentInstallInfo, AgentProfileService, AgentProfileServiceOptions, publish_agent_profile_events,
};
use orq_agent_profile_adapters_4::agent_profile::adapters::{AgentProfileAdapterFactoryContext, create_agent_profile_adapters};
use orq_agent_profile_infra_1::agent_profile::homes::resolve_agent_homes;
use orq_api_3::api_pkg::secret_files::{SECRET_FILES_CHANGED, SECRET_FILES_CHANNEL};
use orq_api_4::api_pkg::agent_chat::handoff::HANDOFF_GIT_STATUS_BYTES;
use orq_api_4::api_pkg::desktops::DESKTOP_CHANNEL;
use orq_api_4::api_pkg::plugins::PluginId;
use orq_api_5::api_pkg::agent_profile::{AGENT_PROFILE_CHANNEL, AgentProfileAgentId};
use orq_api_5::api_pkg::connection::DaemonStoppingReason;
use orq_api_5::api_pkg::session_profiles::SessionProfileAgentId;
use orq_api_5::api_pkg::tailnet::{TAILNET_CHANGED_EVENT, TAILNET_CHANNEL};
use orq_api_5::api_pkg::{
    AgentAccountAgent, GitStatusChangedPayload, PUSH_CHANNEL, PUSH_NOTIFICATION_EVENT_TYPE, RegistryEntry, RegistryKind, SessionActivityEvent,
    SessionAttention,
};
use orq_api_agent_chat_3::api_pkg::agent_chat::adapter_types::AgentAdapterId;
use orq_api_agent_chat_10::api_pkg::agent_chat::secret_requests::SECRET_REQUEST_EVENT_TYPE;
use orq_auth_1::agent_tools::approval_port::{AgentToolsRuntimeDeps, AgentToolsTab, canonical_project_path, connect_executor, create_agent_tools_runtime};
use orq_auth_1::auth::second_factor::{SecondFactorStore, SecondFactorStoreOptions};
use orq_auth_1::auth::sessions::{AuthSessionStore, AuthSessionStoreOptions};
use orq_auth_1::session_tools::session_tools_refresh::{PushToHost, SessionToolsRefreshDeps, SessionToolsRefreshThread, SessionToolsRefresher};
use orq_boxes_github_1::boxes::broker::broker::TokenBrokerSession;
use orq_boxes_lends_1::boxes::wiring::{DaemonBoxesAttachment, DaemonBoxesDeps, create_daemon_boxes};
use orq_boxes_providers_1::boxes::temporary::{TemporaryBoxTools, TemporaryBoxToolsDeps};
use orq_boxes_remote_1::boxes::remote::fs::images::box_image_reader;
use orq_boxes_remote_1::boxes::remote::fs::secret_files::box_aware_secret_file_io;
use orq_boxes_service_1::boxes::tailscale::local::{DaemonHttpAddress, LocalTailscaleDeps, create_local_tailscale};
use orq_boxes_service_2::self_update::service::{SelfUpdateDeps, SelfUpdateService};
use orq_chat_client_1::chat_client::{InternalDaemonApiOptions, create_internal_daemon_api};
use orq_config_3::config_pkg::fs::assert_inside_fs_root;
use orq_config_3::config_pkg::{
    self, AgentAdapterId as SessionToolsAgentId, DaemonConfig, DaemonPaths, ResolveDaemonPathsInput, SubagentCacheTtl, create_default_client_config, expand_vars, resolve_daemon_paths,
};
use orq_contracts_1::mcp::daemon_api_contract::DaemonApi;
use orq_desktops_1::desktops::audio::{DesktopAudioHub, DesktopAudioHubOptions};
use orq_desktops_1::desktops::host_status::{DesktopHostProbe, DesktopHostProbeOptions, resolve_tool};
use orq_desktops_1::desktops::manager::{DesktopManager, DesktopManagerOptions, HostStatusFn};
use orq_desktops_1::desktops::voxl::{ReadVoxlStatus, VoxlProbe, VoxlProbeOptions};
use orq_desktops_automation_1::desktops::automation::engine::open_desktop_automation;
use orq_desktops_automation_1::desktops::automation::screenshot::encode_desktop_screenshot;
use orq_devices_1::devices::tools_port::DeviceToolsPort;
use orq_devices_hosts_2::tailnet::address_users::tailnet_address_users;
use orq_devices_hosts_2::tailnet::service::{TailnetServiceDeps, create_tailnet_service};
use orq_devices_hosts_4::devices::wiring::{DaemonDevicesBoxes, DaemonDevicesDeps, create_daemon_devices};
use orq_github_links_1::github_links::service::{GitHubLinkPreviewService, GitHubLinkPreviewServiceOptions, GitHubReadCredential};
use orq_html_preview_1::gpt_image::service::{GptImageService, GptImageServiceDeps};
use orq_html_preview_1::html_preview::browser::{HtmlPreviewBrowser, HtmlPreviewBrowserOptions};
use orq_html_preview_1::plugins::plugins_service::{PluginsService, PluginsServiceOptions, WritePluginsJson, publish_plugin_events};
use orq_knowledge_1::knowledge::service::{
    KnowledgeLinking, KnowledgeLinkingFactoryPorts, KnowledgeService, KnowledgeServiceOptions, KnowledgeSessionInfo,
};
use orq_knowledge_linking_2::knowledge::linking::daemon_workers::{DaemonWorkerSessionsDeps, create_daemon_worker_sessions};
use orq_knowledge_linking_2::knowledge::linking::indexer_profile::ensure_knowledge_indexer_profile;
use orq_knowledge_linking_2::knowledge::linking::service::{KnowledgeLinkingOptions, KnowledgeLinkingService};
use orq_machines_1::machines::wiring::{DaemonMachinesDeps, create_daemon_machines};
use orq_mcp_6::mcp::daemon_api::LivePath;
use orq_mcp_7::mcp::executor::executor_ports;
use orq_mcp_catalog_1::mcp::catalog::contract::Audience;
use orq_mcp_catalog_2::mcp::catalog::catalog_for;
use orq_repo_identities_1::repo_identities::service::{RepoIdentitiesService, RepoIdentitiesServiceOptions, publish_repo_identity_events};
use orq_root_1::agent_hooks::AgentHooks;
use orq_root_1::daemon_config::load_daemon_config;
use orq_root_1::subagent_cache_ttl::{SubagentCacheTtlController, SubagentCacheTtlControllerOptions};
use orq_root_1::usage_pricing_store::{UsagePricingStore, UsagePricingStoreOptions};
use orq_root_2::browsers::{BrowserManager, BrowserManagerOptions};
use orq_root_2::download::content_disposition;
use orq_root_2::usage_chat_threads::{ChatThreadUsageScanner, ChatThreadUsageScannerOptions};
use orq_root_2::usage_history::{UsageHistory, UsageHistoryOptions};
use orq_root_2::usage_tokens::{AccountHome, TranscriptAgent, UsageTokensScanner, UsageTokensScannerOptions};
use orq_root_3::broadcaster::{Broadcaster, EventPublisher, sink};
use orq_root_3::composer_drafts::{ComposerDraftsService, publish_composer_draft_events};
use orq_root_3::git::{GitService, GitServiceOptions, GitWatcher};
use orq_root_3::recent_projects::{RecentProjectsService, describe_project_path};
use orq_root_3::saved_prompts::{SavedPromptsService, SavedPromptsServiceOptions, publish_saved_prompt_events};
use orq_root_3::speech::engine::SpeechEngine;
use orq_root_4::agent_account_paths::credential_filename;
use orq_root_4::agent_accounts::{AgentAccountsOptions, AgentAccountsService, ImportAccountIdentity, ImportAccountInput};
use orq_root_4::claude_oauth_link::{ClaudeOAuthLinkOptions, ClaudeOAuthLinkService};
use orq_root_4::codex_device_auth::{HttpCodexDeviceAuth, codex_auth_json_from_device_tokens};
use orq_root_4::device_link::{DeviceLinkOptions, DeviceLinkService};
use orq_root_4::grok_device_auth::{HttpGrokDeviceAuth, grok_auth_json_from_device_tokens};
use orq_root_4::model_proxy_retirement::{RetireModelProxyOptions, retire_model_proxy};
use orq_root_4::usage_sources::read_usage_prefs;
use orq_root_4::usage_state::UsageStateFile;
use orq_root_5::build_info::{daemon_build_info, daemon_repo_root};
use orq_root_5::daily_log::{DailyLogOptions, DailyLogStream};
use orq_root_5::push::{PushService, PushServiceOptions, StructuralPushType};
use orq_root_5::tmux::{Tmux, session_path, tmux_available, tmux_version_ok};
use orq_root_5::todos::TodoListManager;
use orq_root_5::url_watcher::UrlWatcher;
use orq_root_5::usage::{UsageReader, UsageService, UsageServiceDeps};
use orq_root_6::accounts::{AccountsService, AccountsServiceOptions, GithubReadCredentialOptions};
use orq_root_6::ansi_activity::ActivityCause;
use orq_root_6::registry::RegistryService;
use orq_root_6::sessions::{
    ISessionManager, SessionError, SessionExtraEnv, SessionExtraEnvContext, SessionManagerOptions, create_session_manager,
};
use orq_secret_files_1::secret_files::vault_store::{SecretVaultStore, SecretVaultStoreOptions};
use orq_secret_files_2::secret_files::service::{SecretFilesProject, SecretFilesService, SecretFilesServiceOptions};
use orq_secrets_1::secrets::wiring::{DaemonSecretsDeps, DaemonSecretsMachines, create_daemon_secrets};
use orq_session_profiles_1::session_profiles::store::{SessionProfileStore, SessionProfileStoreOptions};
use orq_session_profiles_2::session_profiles::imports::{SessionProfileImports, SessionProfileImportsOptions};
use orq_session_profiles_3::session_profiles::launch::{ProfileLaunchResolverOptions, SessionProfileNames, create_profile_launch_resolver};
use orq_session_profiles_3::session_profiles::lifecycle::{
    SessionProfileLifecycle, SessionProfileLifecycleOptions, publish_session_profile_prepare_events,
};
use orq_session_profiles_3::session_profiles::service::{
    SessionProfileComposerCatalog, SessionProfileService, SessionProfileServiceOptions, publish_session_profile_events,
};
use orq_storage_1::storage::gdu::resolve_gdu_binary;
use orq_storage_1::storage::guard::{StorageGuardConfig, create_storage_guard, read_mount_points};
use orq_storage_1::storage::scan_service::{StorageScanService, StorageScanServiceOptions};
use orq_workflows_1::workflows::clock::real_clock;
use orq_workflows_1::workflows::contracts::{AccountsReader, SavedPromptBody};
use orq_workflows_1::workflows::projects::read_git_status_short;
use orq_workflows_2::workflows::run_store::{FileRunStore, RunStoreOptions};
use orq_workflows_2::workflows::secrets::{WorkflowSecretsService, WorkflowSecretsServiceOptions};
use orq_workflows_2::workflows::service::{WorkflowEventsInput, WorkflowService, WorkflowServiceOptions, publish_workflow_events};
use orq_workflows_2::workflows::state_store::{WorkflowStateStore, WorkflowStateStoreOptions};
use orq_workflows_4::workflows::daemon_wiring::{WorkflowDaemonDeps, console_workflow_logger, create_workflow_daemon};
use orq_workflows_agent_1::workflows::agent::cooldowns::create_cooldown_store;
use orq_workflows_agent_3::workflows::agent::validation_catalog::ValidationCatalog;
use rt::date::Date;
use rt::events::{Emitter, Subscription};
use rt::fs::{self, MkdirOptions, ReadStreamOptions, RmOptions};
use rt::json::{self, Value, to_value};
use rt::path::{basename, dirname, join, resolve};
use rt::time::{Timer, monotonic_ms, now_ms, set_timeout};
use rt::{Env, Error, LocalBoxFuture, Result, console, num, os, process, promise, spawn, str16};
use serde::Serialize;
use serde_json::json;
use shutdown::Shutdown;
use std::cell::{Cell, OnceCell, RefCell};
use std::rc::{Rc, Weak};

/// What a daemon starts with; everything absent comes from the process.
#[derive(Clone, Debug, Default)]
pub struct StartDaemonOptions {
    pub cwd: Option<String>,
    pub appdir: Option<String>,
    pub env: Option<Env>,
    pub home_dir: Option<String>,
    /// Node's `process.platform` spelling.
    pub platform: Option<String>,
    pub web_dir: Option<String>,
    /// The previous release's web build (env `ORQUESTER_WEB_FALLBACK_DIR`): hashed assets `web_dir` lacks are served from it.
    pub web_fallback_dir: Option<String>,
}

/// [`RunningDaemon::stop`].
pub type StopDaemon = Rc<dyn Fn() -> LocalBoxFuture<'static, Result<()>>>;

/// A daemon whose transports serve.
#[derive(Clone)]
pub struct RunningDaemon {
    pub daemon_id: String,
    pub socket_path: String,
    pub workspaces_dir: String,
    /// Stop serving and flush every store. Sessions under tmux and the agent host keep running for the next boot.
    pub stop: StopDaemon,
}

/// A service later in the boot order than what refers to it: empty until it is built.
type Late<T> = Rc<OnceCell<T>>;

/// The `[boot]` line's phases.
#[derive(Clone, Default)]
struct BootPhases(Rc<RefCell<Vec<String>>>);

impl BootPhases {
    fn note(&self, name: &str, since: f64) {
        self.0.borrow_mut().push(format!("{name} {}", boot_seconds(monotonic_ms() - since)));
    }
}

/// `1234.5` ms → `"1.2s"`, for the `[boot]` line.
fn boot_seconds(ms: f64) -> String {
    format!("{}s", num::to_fixed(ms / 1000.0, 1))
}

/// Milliseconds since the process started.
fn since_process_start() -> f64 {
    process::uptime() * 1000.0
}

/// Resolve a (possibly relative) appdir to an absolute path, or `None`.
fn resolve_appdir(raw: Option<&str>, cwd: &str) -> Option<String> {
    raw.filter(|raw| !raw.is_empty()).map(|raw| resolve(&[cwd, raw]))
}

fn resolved_paths(paths: &DaemonPaths, config: &DaemonConfig) -> ResolvedPaths {
    let base = paths.base_dir.as_str();
    let fs_root = config.transports.http.fs_root.as_deref().filter(|root| !root.is_empty()).unwrap_or(&config.workspaces_dir);
    ResolvedPaths {
        base_dir: paths.base_dir.clone(),
        daemon_dir: paths.daemon_dir.clone(),
        config_path: paths.config_path.clone(),
        app_config_file: config_pkg::app_config_path(base),
        remotes_file: config_pkg::remotes_config_path(base),
        workspaces_meta_file: config_pkg::workspaces_meta_path(base),
        tmux_socket: config_pkg::tmux_socket_path(base),
        sessions_index_file: config_pkg::sessions_index_path(base),
        browsers_index_file: config_pkg::browsers_index_path(base),
        browser_profiles_dir: config_pkg::browser_profiles_dir(base),
        desktops_index_file: config_pkg::desktops_index_path(base),
        desktops_runtime_dir: config_pkg::desktops_runtime_dir(base),
        todos_index_file: config_pkg::todos_index_path(base),
        recent_projects_file: config_pkg::recent_projects_path(base),
        saved_prompts_file: config_pkg::saved_prompts_path(base),
        composer_drafts_file: config_pkg::composer_drafts_path(base),
        workflows_file: config_pkg::workflows_path(base),
        workflow_state_file: config_pkg::workflow_state_path(base),
        workflow_secrets_file: config_pkg::workflow_secrets_path(base),
        workflow_runs_dir: config_pkg::workflow_runs_dir(base),
        push_config_file: config_pkg::push_config_path(base),
        workspaces_dir: RefCell::new(expand_vars(&config.workspaces_dir, &paths.vars)),
        keys_dir: config_pkg::keys_dir(base),
        accounts_file: config_pkg::accounts_config_path(base),
        fs_root: RefCell::new(expand_vars(fs_root, &paths.vars)),
        logs_dir: RefCell::new(expand_vars(&config.logs_dir, &paths.vars)),
        vars: paths.vars.clone(),
    }
}

/// The full launch env of one agent: account home and the Claude harness options. A chat thread and a terminal launch get EXACTLY the same.
async fn resolve_agent_launch_env(
    app_config_file: String,
    subagent_cache_ttl: Rc<SubagentCacheTtlController>,
    agent_accounts: Rc<AgentAccountsService>,
    entry: RegistryEntry,
    ctx: SessionExtraEnvContext,
) -> Result<Option<SessionExtraEnv>> {
    // Read per launch so a settings change applies to the next session with no daemon restart.
    let agents = read_app_config_file(&app_config_file).await.agents;
    let claude = ClaudeLaunchOptions {
        timeout_minutes: agents.claude_timeout_minutes,
        // Only a Claude launch reads it, and only auto mode has anything to decide.
        subagent_cache_ttl: if entry.id == "claude" {
            subagent_cache_ttl.resolve(agents.claude_subagent_cache_ttl).await
        } else {
            SubagentCacheTtl::FiveMinutes
        },
    };
    let account = agent_accounts.resolve_launch_env(&entry.id, ctx.account_id.as_deref()).await?;
    let account = account.map(|account| SessionExtraEnv {
        env: account.env,
        unset: account.unset.unwrap_or_default(),
        account_id: Some(account.account_id),
    });
    Ok(build_agent_launch_env(&entry.id, &claude, account.as_ref()))
}

/// Stream an attachment the host resolved and guarded, with the headers of the other download routes.
async fn send_attachment(reply: Reply, path: String) -> Result<Payload> {
    let Some(info) = fs::stat(&path).await.ok().filter(|info| info.is_file()) else {
        return reply.code(404).send(json!({ "code": "NOT_FOUND", "message": "Attachment is gone." }));
    };
    reply
        .header("Content-Type", "application/octet-stream")
        .header("Content-Length", info.size.to_string())
        .header("Content-Disposition", content_disposition(&basename(&path)))
        .send(fs::create_read_stream(&path, ReadStreamOptions::default()))
}

/// Every workspace's projects. A project of an archived workspace is hidden from the sidebar, so it counts as archived.
async fn secret_files_projects(resolved: Rc<ResolvedPaths>) -> Result<Vec<SecretFilesProject>> {
    let workspaces = list_workspaces(&resolved.workspaces_dir(), &resolved.workspaces_meta_file).await?;
    let lists = promise::all(workspaces.into_iter().map(|workspace| {
        let resolved = resolved.clone();
        async move {
            let projects = list_projects(&resolved.workspaces_dir(), &workspace.name, &resolved.workspaces_meta_file).await?;
            let archived = workspace.is_archived == Some(true);
            Ok(projects
                .into_iter()
                .map(|project| SecretFilesProject {
                    workspace: project.workspace,
                    name: project.name,
                    path: project.path,
                    repo_key: project.repo_key,
                    is_archived: Some(project.is_archived == Some(true) || archived),
                })
                .collect::<Vec<_>>())
        }
    }))
    .await?;
    Ok(lists.into_iter().flatten().collect())
}

/// Send every chat its manifest again: a group of tools came or went. Nothing to send before the refresher exists.
fn refresh_tools(services: &Late<Rc<Services>>) {
    let refresher = services.get().and_then(|services| services.session_tools_refresher.borrow().clone());
    if let Some(refresher) = refresher {
        spawn(async move { drop(refresher.refresh().await) }).detach();
    }
}

/// The session list's changes → the event bus, the upload store and push.
fn publish_session_events(sessions: &Rc<ChatAwareSessionManager>, broadcaster: &Rc<Broadcaster>, push: &Rc<PushService>, daemon_dir: &str) {
    let lifecycle = sessions.lifecycle();
    let publish = {
        let broadcaster = broadcaster.clone();
        move |r#type: &str, payload: Value| broadcaster.publish("sessions", r#type, payload)
    };
    // A session that went away, on its own ("exited") or closed ("closed"), takes its uploaded files with it.
    let remove_uploads = {
        let daemon_dir = daemon_dir.to_owned();
        move |id: &str| {
            let (daemon_dir, id) = (daemon_dir.clone(), id.to_owned());
            spawn(async move { remove_session_uploads(&daemon_dir, &id).await }).detach();
        }
    };
    let p = publish.clone();
    lifecycle.created.on(move |summary| p("session.created", to_value(summary)));
    let (p, remove) = (publish.clone(), remove_uploads.clone());
    lifecycle.exited.on(move |summary| {
        p("session.exited", to_value(summary));
        remove(&summary.id);
    });
    let p = publish.clone();
    lifecycle.closed.on(move |payload| {
        // The id only: `rolled_back` (a fork's own rollback) is the daemon's business, not a client's.
        p("session.closed", json!({ "id": payload.id }));
        remove_uploads(&payload.id);
    });
    let p = publish.clone();
    lifecycle.updated.on(move |summary| p("session.updated", to_value(summary)));
    // Activity transitions → event bus (all clients render the same dot) AND push: structural hook attentions push per type; bells push
    // only for agent sessions that have never delivered a hook event (no double-notify).
    let (listed, push) = (sessions.clone(), push.clone());
    lifecycle.activity.on(move |event| {
        publish("session.activity", to_value(&SessionActivityEvent { id: event.id.clone(), activity: event.activity.clone() }));
        if event.kind != RegistryKind::Agent && event.kind != RegistryKind::AgentChat {
            return;
        }
        let Some(summary) = listed.get(&event.id) else { return };
        let push = push.clone();
        let structural = match event.activity.attention {
            Some(SessionAttention::NeedsInput) if event.cause == ActivityCause::Hook => Some(StructuralPushType::NeedsInput),
            Some(SessionAttention::Finished) if event.cause == ActivityCause::Hook => Some(StructuralPushType::Finished),
            _ => None,
        };
        if let Some(kind) = structural {
            spawn(async move { push.notify_structural(&summary, kind).await }).detach();
        } else if event.cause == ActivityCause::Bell && !event.has_hook_source {
            spawn(async move { push.notify_attention(&summary).await }).detach();
        }
    });
}

/// Every event of `emitter` on the bus, as `r#type` on `channel`.
fn forward<E: Serialize + 'static>(emitter: &Emitter<E>, broadcaster: &Rc<Broadcaster>, channel: &'static str, r#type: &'static str) {
    let broadcaster = broadcaster.clone();
    emitter.on(move |event| broadcaster.publish(channel, r#type, to_value(event)));
}

/// `value`, cloned per call.
fn always<T: Clone + 'static>(value: &T) -> impl Fn() -> T + Clone + 'static {
    let value = value.clone();
    move || value.clone()
}

/// Build every service, reattach what outlived the last daemon and start the transports.
pub async fn start_daemon(options: StartDaemonOptions) -> Result<RunningDaemon> {
    let mut panics = rt::runtime::panics();
    // Children that are Node read only the standard time from a zone file's path.
    if let Some(zone) = rt::env::get("TZ").and_then(|tz| rt::date::zone_of_file(&tz)) {
        rt::env::set("TZ", zone);
    }
    // The phases' first value is the time spent before this runs.
    let phases = BootPhases::default();
    phases.0.borrow_mut().push(format!("modules {}", boot_seconds(since_process_start())));
    let cwd = match options.cwd {
        Some(cwd) => cwd,
        None => process::cwd()?,
    };
    let env = options.env.unwrap_or_else(rt::env::all);
    let runtime_platform = options.platform.unwrap_or_else(|| os::platform().to_owned());
    let appdir = resolve_appdir(options.appdir.as_deref().or_else(|| env.get("ORQUESTER_APPDIR").map(String::as_str)), &cwd);

    let paths = resolve_daemon_paths(&ResolveDaemonPathsInput {
        home_dir: options.home_dir.unwrap_or_else(os::homedir),
        platform: runtime_platform.clone(),
        cwd: cwd.clone(),
        appdir,
        env: env.clone(),
    });
    let config = load_daemon_config(&paths, &env).await?;
    validate_transport_config(&config)?;

    let base = paths.base_dir.clone();
    let resolved = Rc::new(resolved_paths(&paths, &config));
    let config = Rc::new(RefCell::new(config));
    let userhome = resolved.vars.userhome.clone();
    prepare_dirs(&resolved).await?;
    let logger = console::console();
    let workspaces_dir: Rc<dyn Fn() -> String> = {
        let resolved = resolved.clone();
        Rc::new(move || resolved.workspaces_dir())
    };
    let fs_root: Rc<dyn Fn() -> String> = {
        let resolved = resolved.clone();
        Rc::new(move || resolved.fs_root())
    };
    let write_json: WritePluginsJson = Rc::new(|file, value| Box::pin(async move { write_json_file(&file, &value).await }));
    let daemon_http: Rc<dyn Fn() -> DaemonHttpAddress> = {
        let config = config.clone();
        Rc::new(move || {
            let http = &config.borrow().transports.http;
            DaemonHttpAddress { host: http.host.clone(), port: u16::try_from(http.port).unwrap_or_default() }
        })
    };
    let services_late: Late<Rc<Services>> = Late::default();

    let build_info = daemon_build_info();
    // Self-update: the running commit against its origin's branch, at start and hourly. ORQUESTER_SELF_UPDATE_STATUS is set only by a unit
    // installed with the update units.
    let self_update = SelfUpdateService::new(SelfUpdateDeps {
        repo_root: daemon_repo_root(),
        commit: build_info.commit.clone(),
        status_path: rt::env::get("ORQUESTER_SELF_UPDATE_STATUS").map(|path| str16::trim(&path).to_owned()).filter(|path| !path.is_empty()),
        logger: Some(logger.clone()),
        ..SelfUpdateDeps::new(config_pkg::self_update_request_path(&base))
    });
    // Rolled over at local midnight and at its size cap; old days pruned.
    let log_stream = {
        let resolved = resolved.clone();
        DailyLogStream::new(DailyLogOptions::new(Rc::new(move || resolved.logs_dir())))
    };
    let client_config = Rc::new(create_default_client_config(&paths.socket_path)?);

    // Shared, transport-agnostic services. Sessions live here so they survive client disconnects and are visible across every transport.
    // The backend is tmux-backed (persists across daemon restarts) where a tmux binary is present, and a direct PTY backend elsewhere.
    let registry = RegistryService::new(resolved.daemon_dir.clone());
    let tmux = Rc::new(Tmux::new(resolved.tmux_socket.clone()));
    let agent_hooks = AgentHooks::new(resolved.daemon_dir.clone(), userhome.clone(), None);
    let agent_accounts = AgentAccountsService::new(AgentAccountsOptions {
        index_file: config_pkg::agent_accounts_file(&base),
        accounts_dir: config_pkg::agent_accounts_dir(&base),
        userhome: userhome.clone(),
        now: Rc::new(now_ms),
        logger: Some(logger.clone()),
    });
    // The user's model prices, installed before anything prices usage.
    let usage_pricing =
        UsagePricingStore::new(UsagePricingStoreOptions { path: config_pkg::usage_pricing_file(&base), now: None, logger: Some(logger.clone()) });
    usage_pricing.load().await;
    // The hourly usage ledger the Usage view reads: it keeps what the scanners saw after the transcripts are gone. Loaded before the first
    // scan folds records in.
    let usage_history = UsageHistory::new(UsageHistoryOptions {
        path: config_pkg::usage_history_file(&base),
        workspaces_dir: workspaces_dir.clone(),
        now: None,
        logger: Some(logger.clone()),
    });
    usage_history.load().await;
    let usage_tokens = {
        let scanner: Late<Weak<UsageTokensScanner>> = Late::default();
        let (scanned, history, accounts) = (scanner.clone(), usage_history.clone(), agent_accounts.clone());
        let usage_tokens = UsageTokensScanner::new(UsageTokensScannerOptions {
            userhome: userhome.clone(),
            cache_file: config_pkg::usage_tokens_cache_file(&base),
            now: Rc::new(now_ms),
            // The first scan is merged at once; later ones every few minutes, or when the history is read.
            on_scanned: Some(Rc::new(move || {
                if let Some(scanner) = scanned.get().and_then(Weak::upgrade) {
                    history.scanned(scanner);
                }
            })),
            // Token-transcript scanning knows the Claude/Codex session formats only; grok homes are skipped.
            account_homes: Some(Rc::new(move || {
                let list = accounts.list().accounts;
                list.iter()
                    .filter_map(|account| {
                        let agent = match account.agent {
                            AgentAccountAgent::Claude => TranscriptAgent::Claude,
                            AgentAccountAgent::Codex => TranscriptAgent::Codex,
                            AgentAccountAgent::Grok => return None,
                        };
                        Some(AccountHome { agent, home: accounts.home_path(account.agent.as_str(), &account.id) })
                    })
                    .collect()
            })),
            read_chunk_bytes: None,
            logger: None,
        });
        let _ = scanner.set(Rc::downgrade(&usage_tokens));
        usage_tokens
    };
    // Grok's and OpenCode's usage, from Orquester's own chat logs (they have no transcript the scanner reads).
    let chat_thread_usage = ChatThreadUsageScanner::new(ChatThreadUsageScannerOptions {
        threads_dir: config_pkg::agent_chat_threads_dir(&base),
        max_line_bytes: None,
        chunk_bytes: None,
        agents: vec!["grok".into(), "opencode".into()],
        now: Rc::new(now_ms),
        logger: Some(logger.clone()),
    });
    // Auto mode of the Claude subagent cache lifetime decides from the requests the scanner already holds. A daemon that just started has
    // scanned nothing: ask for a scan and keep the stored decision until it is in.
    let subagent_cache_ttl = {
        let usage_tokens = usage_tokens.clone();
        SubagentCacheTtlController::new(SubagentCacheTtlControllerOptions {
            state_file: config_pkg::subagent_cache_ttl_state_file(&base),
            now: Rc::new(now_ms),
            requests: Rc::new(move |since_ms| {
                let requests = usage_tokens.subagent_requests(since_ms);
                if requests.is_none() {
                    usage_tokens.request_recompute();
                }
                requests
            }),
            logger: None,
        })
    };
    let agent_launch_env = {
        let (file, ttl, accounts) = (resolved.app_config_file.clone(), subagent_cache_ttl.clone(), agent_accounts.clone());
        move |entry: RegistryEntry, ctx: SessionExtraEnvContext| resolve_agent_launch_env(file.clone(), ttl.clone(), accounts.clone(), entry, ctx)
    };

    // Web push and the event bus are built here because the agent-chat service needs both, and it in turn has to exist before the session
    // manager, which persists its tab records.
    let broadcaster = Rc::new(Broadcaster::new());
    let publisher: Rc<dyn EventPublisher> = broadcaster.clone();
    // Every push also goes on the event bus: the desktop app shows it as a native notification.
    let push = {
        let broadcaster = broadcaster.clone();
        PushService::new(
            resolved.push_config_file.clone(),
            Some(logger.clone()),
            PushServiceOptions {
                on_notification: Some(Rc::new(move |event| {
                    broadcaster.publish(PUSH_CHANNEL, PUSH_NOTIFICATION_EVENT_TYPE, to_value(event));
                    Ok(())
                })),
                ..Default::default()
            },
        )
    };

    // Chromium resolves through the registry's probed browser entries; no bundled download. Only Chromium-family browsers speak CDP.
    let resolve_chromium: Rc<dyn Fn() -> Option<String>> = {
        let registry = registry.clone();
        Rc::new(move || {
            let usable = |entry: &RegistryEntry| {
                CHROMIUM_FAMILY_IDS.contains(&entry.id.as_str()) && entry.enabled && entry.resolved_bin.as_deref().is_some_and(|bin| !bin.is_empty())
            };
            registry.list().browsers.into_iter().find(usable).and_then(|entry| entry.resolved_bin)
        })
    };

    // The supervised agent host. `init()` runs after `sessions.reattach()`, so the chat tab records are already loaded.
    let tmux_usable = tmux_available() && tmux_version_ok();
    // Agent pages: previews and publish-time heights, in a browser of their own per call, never the browser tabs' process. The profiles a
    // daemon that died mid-preview left behind are swept at boot.
    let html_preview = {
        let resolve_chromium = resolve_chromium.clone();
        HtmlPreviewBrowser::new(HtmlPreviewBrowserOptions {
            log: Some(Rc::new(warn_with_error)),
            ..HtmlPreviewBrowserOptions::new(move || resolve_chromium())
        })
    };
    {
        let html_preview = html_preview.clone();
        spawn(async move {
            let removed = html_preview.sweep_stale_profiles(None).await;
            if !removed.is_empty() {
                console::log(&format!("[html-preview] removed {} stale preview profile(s)", removed.len()));
            }
        })
        .detach();
    }
    let git_late: Late<Rc<GitService>> = Late::default();
    let agent_chat = AgentChatService::new(AgentChatServiceOptions {
        base_dir: base.clone(),
        now: None,
        daemon_socket_path: Some(paths.socket_path.clone()),
        platform: runtime_platform.clone(),
        cwd: cwd.clone(),
        session_path: session_path(),
        env: env.clone(),
        tmux: tmux_usable.then(|| Rc::new(ServiceTmux(tmux.clone())) as Rc<dyn SupervisorTmux>),
        broadcaster: broadcaster.clone(),
        push: push.clone(),
        registry_entry: {
            let registry = registry.clone();
            Rc::new(move |ref_id| registry.get(ref_id))
        },
        resolve_launch_env: {
            let launch_env = agent_launch_env.clone();
            Rc::new(move |entry, ctx| {
                let launch_env = launch_env(entry, ctx);
                Box::pin(async move {
                    Ok(launch_env.await?.map(|SessionExtraEnv { env, unset, account_id }| ChatLaunchEnv { env, unset, account_id, server_pool: None }))
                })
            })
        },
        html_preview: Some(html_preview.clone()),
        // "Sign in again" only when NO account of the family is valid: the host probes under the daemon user's own login, which may well be
        // stale while every managed account is fine.
        list_managed_accounts: {
            let accounts = agent_accounts.clone();
            Some(Rc::new(move || accounts.list()))
        },
        system_claude_config_file: {
            let dir = env.get("CLAUDE_CONFIG_DIR").filter(|dir| !dir.is_empty()).unwrap_or(&userhome);
            Rc::new(always(&join(&[dir, ".claude.json"])))
        },
        send_attachment: Rc::new(|reply, path| Box::pin(send_attachment(reply, path))),
        // The ONE path a chat launch may grant Claude project trust for. Accepting the request's `cwd` would let a client permanently enable
        // an arbitrary directory's Claude hooks (arbitrary shell as the daemon user). Same confinement the fs routes use: realpath, inside
        // `fs_root`.
        resolve_trusted_project_dir: {
            let fs_root = fs_root.clone();
            Rc::new(move |project_path| {
                let root = fs_root();
                Box::pin(async move { if project_path.is_empty() { Ok(None) } else { Ok(assert_inside_fs_root(&root, &project_path).await.ok()) } })
            })
        },
        // html_render / html_preview read a box project's images in its box. Read per call: no page is published before `services` exists.
        local_images: {
            let services = services_late.clone();
            Some(Rc::new(move |project_dir| box_image_reader(services.get().and_then(|services| services.box_registry.as_deref()), project_dir)))
        },
        // "Continue in another agent": the working tree handed over with the transcript, read as the workflow handoff reads it.
        git_status_short: {
            let git = git_late.clone();
            Some(Rc::new(move |project_path| {
                let git = git.get().cloned();
                Box::pin(async move {
                    let git = git.ok_or_else(|| Error::new("git does not exist yet"))?;
                    read_git_status_short(&*git, &project_path, HANDOFF_GIT_STATUS_BYTES).await
                })
            }))
        },
        session_profiles: None,
        logger: Some(logger.clone()),
    });

    // Git hosting accounts and the built-in plugins are built here (started below) because the box modules need both before the session
    // manager exists.
    let accounts = AccountsService::new(resolved.accounts_file.clone(), resolved.keys_dir.clone(), AccountsServiceOptions::default());
    // Built-in plugins: started before any transport serves or any chat or workflow run starts, so new sessions already see the preload.
    let plugins = PluginsService::new(PluginsServiceOptions {
        env: Some(env.clone()),
        logger: Some(logger.clone()),
        ..PluginsServiceOptions::new(base.clone(), workspaces_dir.clone(), write_json.clone())
    })?;
    publish_plugin_events(&plugins, publisher.clone());
    // voxl, the optional H.264 desktop streamer: this host's binary, which VM desktops get a copy of.
    let voxl_probe = VoxlProbe::new(VoxlProbeOptions { base_dir: base.clone(), env: Some(Rc::new(always(&env))), path: None });
    let voxl_status: ReadVoxlStatus = {
        let voxl_probe = voxl_probe.clone();
        Rc::new(move || {
            let voxl_probe = voxl_probe.clone();
            Box::pin(async move { Ok(voxl_probe.status().await) })
        })
    };
    // Tailscale on this host: the boxes' Connection card and the tailnet service share it (and so its one queue of `tailscale serve`
    // changes).
    let local_tailscale = create_local_tailscale(LocalTailscaleDeps::new(daemon_http.clone()));
    let boxes = create_daemon_boxes(DaemonBoxesDeps {
        voxl_status: Some(voxl_status.clone()),
        local_tailscale: Some(local_tailscale.clone()),
        base_dir: base.clone(),
        keys_dir: resolved.keys_dir.clone(),
        home: userhome.clone(),
        env: env.clone(),
        daemon_http,
        accounts: accounts.clone(),
        agent_accounts: agent_accounts.clone(),
        plugins: plugins.clone(),
        broadcaster: publisher.clone(),
        catalog: registry.clone(),
        workspaces_dir: workspaces_dir.clone(),
        accounts_file: resolved.accounts_file.clone(),
        workspaces_meta_file: resolved.workspaces_meta_file.clone(),
        write_json: write_json.clone(),
        session_path: Rc::new(session_path),
        // Agent SSH: the opt-in `Include ~/.ssh/orquester/*.conf` line in ~/.ssh/config.
        ssh_config_include: {
            let file = resolved.app_config_file.clone();
            Some(Rc::new(move || {
                let file = file.clone();
                Box::pin(async move { Ok(read_app_config_file(&file).await.agents.ssh_config_include) })
            }))
        },
        logger: logger.clone(),
    });
    // Tailnet: the daemon's tailnet HTTPS address with its 30 s repair, the operator grant and shared previews, whether or not the boxes
    // plugin is on. It compares serve routes with where the HTTP transport actually listens.
    let http_listening: Rc<RefCell<Option<DaemonHttpAddress>>> = Rc::default();
    let tailnet = create_tailnet_service(TailnetServiceDeps {
        local: local_tailscale.clone(),
        file: config_pkg::tailnet_store_path(&base),
        write_json,
        listening: {
            let http_listening = http_listening.clone();
            Rc::new(move || http_listening.borrow().clone())
        },
        probe: None,
        // A box project's port is shared through its host forward.
        host_port_for: {
            let boxes = boxes.clone();
            Some(Rc::new(move |project_path, port| {
                let boxes = boxes.clone();
                Box::pin(async move {
                    let port = u16::try_from(port).map_err(|_| Error::range_error(format!("{port} is not a port")))?;
                    Ok(boxes.preview_host_port(&project_path, port).await?.map(i64::from))
                })
            }))
        },
        publish: {
            let broadcaster = broadcaster.clone();
            Rc::new(move |payload| broadcaster.publish(TAILNET_CHANNEL, TAILNET_CHANGED_EVENT, to_value(&payload)))
        },
        // Turning the address off asks first while boxes or paired machines dial it.
        address_users: {
            let boxes = boxes.clone();
            Some(Rc::new(move |addresses| tailnet_address_users(&boxes.service.settings.connection_settings(), &boxes.registry.list(), addresses)))
        },
        logger: Some(logger.clone()),
    });

    // A box project's terminals run in its box; the host manager stays the only writer of `sessions.json` (box terminals and chat tabs
    // contribute their records to it).
    let every_account = agent_accounts.clone();
    let pty_sessions = boxes.wrap_sessions(
        |index_contributor| {
            create_session_manager(
                registry.clone(),
                tmux.clone(),
                &resolved.sessions_index_file,
                SessionManagerOptions {
                    resolve_extra_env: Some(Rc::new(move |entry, ctx| {
                        let launch_env = (entry.kind == RegistryKind::Agent).then(|| agent_launch_env(entry, ctx));
                        Box::pin(async move {
                            let Some(launch_env) = launch_env else { return Ok(None) };
                            launch_env.await.map_err(|error| SessionError::new(error.message()).into())
                        })
                    })),
                    daemon_sock_path: Some(paths.socket_path.clone()),
                    on_agent_launch: Some(Rc::new(move |entry, launch_env| {
                        let ensured = agent_hooks.ensure_for_entry(&entry.id, &launch_env);
                        Box::pin(async move {
                            ensured.await;
                            Ok(())
                        })
                    })),
                    index_contributor: Some(index_contributor),
                    all_account_ids: Some(Rc::new(move || every_account.list().accounts.into_iter().map(|account| account.id).collect())),
                },
            )
        },
        agent_chat.index_contributor(),
    );
    {
        let pty_sessions = pty_sessions.clone();
        agent_chat.set_persist(Rc::new(move || pty_sessions.persist_index_now()));
    }

    // The delegate stop cascade: a chat stopped, interrupted or closed stops the chats it delegated tasks to. Its interrupts go through the
    // daemon's own API (`attach_api` below); a close is heard here, while the closing tab's record is still readable.
    let delegate_stops =
        DelegateStopCascade::new(DelegateStopCascadeOptions { logger: Some(logger.clone()), ..DelegateStopCascadeOptions::new(agent_chat.chat.clone()) });

    // One session list over both backends, so every existing surface treats `agent-chat` as the agent kind without learning a second
    // service.
    let sessions = {
        let late: Late<Rc<ChatAwareSessionManager>> = Late::default();
        let tabs = ChatTabs { agent_chat: agent_chat.clone(), delegate_stops: delegate_stops.clone(), sessions: late.clone() };
        let sessions = ChatAwareSessionManager::new(pty_sessions, agent_chat.chat.clone(), Rc::new(tabs));
        let _ = late.set(sessions.clone());
        sessions
    };
    // Whether the tab records loaded (set by the reattach below): until then a queued merge never takes a missing tab for a deleted thread.
    let reattached = Rc::new(Cell::new(false));
    let sessions_loaded: Rc<dyn Fn() -> bool> = {
        let reattached = reattached.clone();
        Rc::new(move || reattached.get())
    };
    // Thread lineage: the merge-back queue survives a restart; its delivery starts once the daemon's own API exists (`attach_api` below).
    let lineage = LineageService::new(LineageServiceOptions {
        logger: Some(logger.clone()),
        // Both tabs of a merge show it while the parent has not taken it.
        set_pending_merges: {
            let chat = agent_chat.chat.clone();
            Some(Rc::new(move |session_id, merges| drop(chat.set_pending_merges(session_id, &merges))))
        },
        sessions_loaded: Some(sessions_loaded.clone()),
        ..LineageServiceOptions::new(agent_chat.chat.clone(), config_pkg::agent_chat_merge_outbox_file(&base))
    });
    lineage.load().await;
    // Git in a box project runs in its box.
    let git = GitService::with_options(GitServiceOptions { runner: None, route: Some(boxes.git_route.clone()) });
    let _ = git_late.set(git.clone());
    let todos = TodoListManager::new(resolved.todos_index_file.clone(), Some(logger.clone()));
    todos.load().await;
    let recent_projects = {
        let meta_file = resolved.workspaces_meta_file.clone();
        Rc::new(RecentProjectsService::new(
            &resolved.recent_projects_file,
            workspaces_dir.clone(),
            Some(logger.clone()),
            // The same tolerant side-table read the listings use, so a recents row is behind the archive curtain exactly when the sidebar's is.
            Some(Rc::new(move || {
                let meta_file = meta_file.clone();
                Box::pin(async move { Ok(read_workspaces_meta(&meta_file).await) })
            })),
        ))
    };
    recent_projects.load().await;
    // The saved-prompt library. A first run seeds the starter prompts; a file it cannot read is moved aside, never written over.
    let saved_prompts = SavedPromptsService::new(SavedPromptsServiceOptions {
        file: resolved.saved_prompts_file.clone(),
        git: Some(git.clone()),
        workspaces_dir: workspaces_dir.clone(),
        fs_root: fs_root.clone(),
        logger: Some(logger.clone()),
    });
    saved_prompts.load().await;
    let composer_drafts = ComposerDraftsService::new(resolved.composer_drafts_file.clone(), Some(logger.clone()));
    composer_drafts.load().await;
    // Repo identities: a file it cannot read is moved aside, never written over; unreferenced icon files are swept.
    let repo_identities = RepoIdentitiesService::new(RepoIdentitiesServiceOptions {
        file: config_pkg::repo_identities_path(&base),
        icons_dir: config_pkg::repo_icons_dir(&base),
        logger: Some(logger.clone()),
    });
    repo_identities.load().await;
    // GitHub link previews: read with the git account bound to the project's workspace when it has a GitHub token (else another stored
    // GitHub account, else anonymously). In memory only; the token never leaves the service.
    let github_links = {
        let (resolved, accounts) = (resolved.clone(), accounts.clone());
        GitHubLinkPreviewService::new(GitHubLinkPreviewServiceOptions {
            logger: Some(logger.clone()),
            ..GitHubLinkPreviewServiceOptions::new(Rc::new(move |input| {
                let (resolved, accounts) = (resolved.clone(), accounts.clone());
                Box::pin(async move {
                    let project_path = input.project_path.filter(|path| !path.is_empty());
                    let described = project_path.and_then(|path| describe_project_path(&resolved.workspaces_dir(), &path));
                    let preferred_account_id = match described {
                        Some(described) => {
                            let meta = read_workspaces_meta(&resolved.workspaces_meta_file).await;
                            meta.workspaces.into_iter().find(|workspace| workspace.name == described.workspace).and_then(|workspace| workspace.git_account_id)
                        }
                        None => None,
                    };
                    let credential = accounts.github_read_credential(&GithubReadCredentialOptions { owner: input.owner, preferred_account_id }).await?;
                    Ok(credential.map(|credential| GitHubReadCredential { account_id: credential.account_id, token: credential.token }))
                })
            }))
        })
    };
    // Built-in plugins: built above (with the box modules), started here.
    plugins.start().await;
    // The box records load (a reattached box terminal finds its box) and the plugin switch is followed.
    boxes.start().await;
    // Machines: tailnet peers and paired machines with the owner's policy, after the box records loaded. Its agent tool follows whether any
    // machine is visible.
    let tools_changed: Rc<dyn Fn()> = {
        let services = services_late.clone();
        Rc::new(move || refresh_tools(&services))
    };
    let machines = create_daemon_machines(DaemonMachinesDeps {
        base_dir: base.clone(),
        boxes: boxes.clone(),
        broadcaster: publisher.clone(),
        local_tailscale: Some(local_tailscale),
        agent_tools_changed: Some(tools_changed.clone()),
        logger: Some(logger.clone()),
    });
    machines.start().await;
    // Secrets management: named secrets agents use without reading them, run with a command on the host or a paired machine. A store it
    // cannot load leaves it read-only (503).
    let secrets = create_daemon_secrets(DaemonSecretsDeps {
        file: config_pkg::secrets_store_path(&base),
        workspaces_dir: workspaces_dir.clone(),
        fs_root: fs_root.clone(),
        git: git.clone(),
        plugins: plugins.clone(),
        broadcaster: publisher.clone(),
        machines: {
            let (machines, boxes) = (machines.clone(), boxes.clone());
            Rc::new(move || Some(DaemonSecretsMachines { registry: machines.registry.clone(), hub: boxes.hub.clone() }))
        },
        // Its tools follow the plugin switch: every chat's manifest is sent again.
        tools_changed: Some(tools_changed.clone()),
        logger: Some(logger.clone()),
    });
    secrets.start().await;
    // Secret files: one vault per repo per workspace, synced to every clone while the plugin is on. A store it cannot load leaves it
    // read-only (503).
    let secret_vaults =
        SecretVaultStore::new(SecretVaultStoreOptions { dir: config_pkg::secret_files_dir(&base), now: None, logger: Some(logger.clone()) });
    secret_vaults.load().await;
    let secret_files = {
        // A clone in a box project is read, written and watched in its box. Read per call: the service starts only after `services` exists.
        let services = services_late.clone();
        let io = box_aware_secret_file_io(Rc::new(move || services.get().and_then(|services| services.box_registry.clone())));
        let (listed, enabled, changes, bus) = (resolved.clone(), plugins.clone(), plugins.clone(), broadcaster.clone());
        SecretFilesService::new(SecretFilesServiceOptions {
            // Every clone write checks the clone root's realpath stays inside the (current) workspaces root.
            workspaces_root: Some(workspaces_dir.clone()),
            files: Some(io.files),
            watch: Some(io.watch),
            dir_identity: Some(io.dir_identity),
            logger: Some(logger.clone()),
            ..SecretFilesServiceOptions::new(
                secret_vaults,
                Rc::new(move || Box::pin(secret_files_projects(listed.clone()))),
                Rc::new(move || {
                    let plugins = enabled.clone();
                    Box::pin(async move { Ok(plugins.get(PluginId::SecretFiles).await?.enabled) })
                }),
                Rc::new(move |listener| {
                    changes.events.on(move |response| listener(response.plugins.iter().any(|plugin| plugin.id == PluginId::SecretFiles && plugin.enabled)))
                }),
                Rc::new(move |payload| {
                    bus.publish(SECRET_FILES_CHANNEL, SECRET_FILES_CHANGED, to_value(&payload));
                    Ok(())
                }),
            )
        })
    };
    // Automated workflows: definitions, secrets, runs and runtime state. Each store is tolerant at load (a file it cannot parse is moved
    // aside, one it cannot read leaves that store read-only, 503 WORKFLOWS_UNAVAILABLE), so none of them blocks boot. The ENGINE is attached
    // later; until then the routes serve definitions, secrets and run history from these stores alone.
    let workflow_secrets =
        WorkflowSecretsService::new(WorkflowSecretsServiceOptions { file: resolved.workflow_secrets_file.clone(), logger: Some(logger.clone()) });
    workflow_secrets.load().await;
    // The agent catalogue validation checks chains against, and the Agent Profiles that exist (an agent block naming a missing one warns):
    // both built below, nothing is checked before.
    let workflow_catalog: Late<Rc<dyn ValidationCatalog>> = Late::default();
    let workflow_profiles: Late<Rc<SessionProfileNames>> = Late::default();
    let workflows = {
        let (secret_names, prompts) = (workflow_secrets.clone(), saved_prompts.clone());
        let (profiles, catalog) = (workflow_profiles.clone(), workflow_catalog.clone());
        WorkflowService::new(WorkflowServiceOptions {
            file: resolved.workflows_file.clone(),
            logger: Some(logger.clone()),
            secret_names: Some(Rc::new(move |workflow_id| secret_names.names(workflow_id))),
            saved_prompt_ids: Some(Rc::new(move || prompts.all_ids())),
            session_profile_ids: Some(Rc::new(move || profiles.get().and_then(|names| names.live_ids()))),
            agent_catalog: Some(Rc::new(move || catalog.get().and_then(|catalog| catalog.current()))),
        })
    };
    workflows.load().await?;
    let workflow_runs = FileRunStore::new(RunStoreOptions { dir: resolved.workflow_runs_dir.clone(), logger: Some(logger.clone()) });
    workflow_runs.init().await;
    let workflow_state =
        WorkflowStateStore::new(WorkflowStateStoreOptions { path: resolved.workflow_state_file.clone(), logger: Some(logger.clone()) });
    workflow_state.load().await;
    // Push a project's git status to whoever is looking at it. The watcher polls ONLY projects with a live `/events?project=…` subscriber
    // and only emits on a real change.
    let git_watcher = {
        let broadcaster = broadcaster.clone();
        GitWatcher::new(
            git.clone(),
            Rc::new(move |path, status| {
                let payload = GitStatusChangedPayload { path: path.to_owned(), status: status.clone() };
                broadcaster.publish("projects", "project.git.changed", to_value(&payload));
            }),
        )
    };
    // Stream registry changes to clients. The same event is the ONLY place the daemon learns that an install or update finished or that an
    // agent's version moved, so it is also where the agent host is told to re-probe that provider: otherwise a CLI updated from Settings →
    // Agents leaves the host serving the catalog it probed under the old binary.
    {
        let (broadcaster, agent_chat) = (broadcaster.clone(), agent_chat.clone());
        registry.events.on(move |entry| {
            broadcaster.publish("registry", "registry.changed", to_value(entry));
            agent_chat.on_registry_entry_changed(entry);
        });
    }
    forward(&agent_accounts.events, &broadcaster, "agent-accounts", "agent-accounts.changed");
    let usage_state = UsageStateFile::new(config_pkg::usage_state_file(&base), None);
    usage_state.load().await;
    let account_usage = Rc::new(AccountUsage {
        userhome: userhome.clone(),
        grok_cli_home: rt::env::truthy("GROK_HOME").unwrap_or_else(|| join(&[&userhome, ".grok"])),
        agent_accounts: agent_accounts.clone(),
        sessions: sessions.clone(),
        state: usage_state.clone(),
        claude: RefCell::default(),
        codex: RefCell::default(),
        grok: RefCell::default(),
    });
    let usage = {
        let reader = |agent: AgentAccountAgent| -> UsageReader {
            let account_usage = account_usage.clone();
            Rc::new(move || Box::pin(account_usage.clone().read(agent)))
        };
        let file = resolved.app_config_file.clone();
        UsageService::new(UsageServiceDeps {
            fetch_claude: reader(AgentAccountAgent::Claude),
            read_codex: reader(AgentAccountAgent::Codex),
            read_grok: Some(reader(AgentAccountAgent::Grok)),
            get_prefs: Rc::new(move || {
                let file = file.clone();
                Box::pin(async move { read_usage_prefs(&file).await })
            }),
        })
    };
    forward(&usage.events.changed, &broadcaster, "usage", "usage.changed");
    // Live usage: every Claude chat thread reports its account's windows off its own model responses; the host hands the latest on in the
    // thread's summary. It goes to that account's source: numbers that move with every response, at no cost to the usage endpoint's budget,
    // which is then asked only for idle accounts.
    let live_recompute: Rc<RefCell<Option<Timer>>> = Rc::default();
    {
        let (registry, usage, live_recompute) = (registry.clone(), usage.clone(), live_recompute.clone());
        agent_chat.set_usage_limits_listener(Rc::new(move |reading| {
            let adapter = registry.get(&reading.ref_id).and_then(|entry| entry.chat).map(|chat| chat.adapter);
            if adapter != Some(AgentAdapterId::Claude) || !account_usage.ingest_live(&reading) || live_recompute.borrow().is_some() {
                return Ok(());
            }
            let (usage, pending) = (usage.clone(), live_recompute.clone());
            let timer = set_timeout(1_000, move || {
                *pending.borrow_mut() = None;
                usage.recompute().detach();
            });
            *live_recompute.borrow_mut() = Some(timer.unref());
            Ok(())
        }));
    }
    // NOT started here: the first recompute needs the managed-accounts index (loaded by `agent_accounts.init()` below). Started before it,
    // the boot reading saw zero managed accounts, fell back to the System login (expired on a host that only uses managed accounts) and
    // cached "Claude: not logged in" for a full 5-minute tick after every daemon restart.
    usage_tokens.init().await;
    subagent_cache_ttl.init().await;
    watch_transcripts(&userhome, &usage, &usage_tokens);
    registry.init().await;
    let reattach_started = monotonic_ms();
    // Reattach to any tmux sessions that outlived a previous daemon process. Best-effort: a tmux/socket error must not block startup.
    match sessions.reattach().await {
        Ok(()) => reattached.set(true),
        Err(error) => console::error(&format!("Session reattach failed {error:?}")),
    }
    phases.note("sessions", reattach_started);
    // The removed model proxy's one-time handover: stop it and hand the accounts it refreshed back to the refresher started below, fresher
    // tokens first.
    retire_model_proxy(RetireModelProxyOptions {
        daemon_dir: resolved.daemon_dir.clone(),
        kill_service_session: (tmux_available() && tmux_version_ok()).then(|| {
            let tmux = tmux.clone();
            Rc::new(move |name: String| -> LocalBoxFuture<'static, Result<()>> {
                let tmux = tmux.clone();
                Box::pin(async move {
                    tmux.kill_service_session(&name).await;
                    Ok(())
                })
            }) as Rc<dyn Fn(String) -> LocalBoxFuture<'static, Result<()>>>
        }),
        managed_credential_path: {
            let accounts = agent_accounts.clone();
            Rc::new(move |agent, id| join(&[&accounts.home_path(agent.as_str(), id), credential_filename(agent)]))
        },
    })
    .await;
    agent_accounts.init().await?;
    // Panes alive without a tab record: their uploads and account homes are still in use.
    let unclaimed_panes = sessions.unclaimed_panes();
    // After reattach, so a tab still running under a deleted account keeps its home until it is closed; skipped while a live pane's account
    // is unknown.
    if reattached.get() && unclaimed_panes.is_empty() {
        for dir in agent_accounts.prune_orphan_homes(&sessions.live_account_ids()).await {
            console::warn(&format!("Removed orphan account home {dir}"));
        }
    }
    // Box sessions never refresh, so they never stop the daemon refresher.
    {
        let sessions = sessions.clone();
        agent_accounts.start_refresher(Rc::new(move || {
            let released = sessions.clone();
            spawn(async move { released.release_ended_panes().await }).detach();
            sessions.host_local_account_ids()
        }));
    }
    // First usage reading only now: managed accounts are loaded and reattached sessions are known (its token-freshness pass consults them).
    usage.start();
    // Sweep terminal-upload dirs for sessions that didn't survive (orphans from a crash). Without the tab records nothing says which are
    // orphans.
    if reattached.get() {
        let live_ids = sessions.list(None).into_iter().map(|summary| summary.id).chain(unclaimed_panes).collect();
        sweep_orphan_uploads(&resolved.daemon_dir, &live_ids).await;
    }
    publish_session_events(&sessions, &broadcaster, &push, &resolved.daemon_dir);

    // Clients reconcile their to-do lists by id from the full record.
    forward(&todos.lifecycle.created, &broadcaster, "todos", "todo.created");
    forward(&todos.lifecycle.updated, &broadcaster, "todos", "todo.updated");
    forward(&todos.lifecycle.deleted, &broadcaster, "todos", "todo.deleted");
    // The whole list (short, capped at 30): a client just replaces its copy.
    forward(&recent_projects.lifecycle.changed, &broadcaster, "projects", "recentProjects.changed");
    publish_saved_prompt_events(&saved_prompts, publisher.clone());
    publish_composer_draft_events(&composer_drafts, publisher.clone());
    publish_repo_identity_events(&repo_identities, publisher.clone());

    // Settings → Agent config: the manager of each agent CLI's own global config. Built here, after `registry.init()` (an adapter takes its
    // CLI's resolved bin) and `agent_accounts.init()` (Codex writes hook trust for every managed home). Its watchers are armed once the
    // transports serve and closed at stop.
    let agent_profile_homes = resolve_agent_homes(&env, Some(&userhome));
    let agent_profile_late: Late<Rc<AgentProfileService>> = Late::default();
    // Git and upload imports; `existing` marks the candidates the agent already has.
    let agent_profile_imports = {
        let agent_profile = agent_profile_late.clone();
        ProfileImportStore::new(ProfileImportStoreOptions::new(
            config_pkg::agent_profile_imports_dir(&base),
            Rc::new(move |target| {
                let agent_profile = agent_profile.get().cloned();
                Box::pin(async move {
                    // An Agent Profile scan (`portable`) marks `exists` against the profile itself.
                    let ImportTarget::Agent(agent) = target else { return Ok(IndexSet::new()) };
                    let agent_profile = agent_profile.ok_or_else(|| Error::new("the agent profile service does not exist yet"))?;
                    Ok(agent_profile.snapshot(agent).await?.items.iter().map(|item| format!("{}:{}", item.kind, item.name)).collect())
                })
            }),
            Rc::new(ConsoleLog),
        ))
    };
    let resolved_bin: Rc<dyn Fn(AgentProfileAgentId) -> Option<String>> = {
        let registry = registry.clone();
        Rc::new(move |agent| registry.get(agent.as_str()).and_then(|entry| entry.resolved_bin))
    };
    let agent_profile = {
        let adapters = create_agent_profile_adapters(&AgentProfileAdapterFactoryContext {
            homes: agent_profile_homes.clone(),
            appdir: base.clone(),
            bin: resolved_bin.clone(),
            // OpenCode has no managed accounts; the other three list their family's homes.
            account_homes: {
                let accounts = agent_accounts.clone();
                Rc::new(move |agent| {
                    let homes = match agent {
                        AgentProfileAgentId::Opencode => Vec::new(),
                        _ => {
                            let list = accounts.list().accounts;
                            let own = list.iter().filter(|account| account.agent.as_str() == agent.as_str());
                            own.map(|account| accounts.home_path(agent.as_str(), &account.id)).collect()
                        }
                    };
                    Box::pin(async move { Ok(homes) })
                })
            },
            logger: Rc::new(ConsoleLog),
            now: Rc::new(Date::now),
        });
        // Read per call: an install or update from Settings > Agents patches the entry in place.
        let (installs, chat) = (registry.clone(), agent_chat.clone());
        let agent_info = Rc::new(move |agent: AgentProfileAgentId| {
            let entry = installs.get(agent.as_str()).filter(|entry| entry.enabled && entry.resolved_bin.as_deref().is_some_and(|bin| !bin.is_empty()));
            AgentInstallInfo { installed: entry.is_some(), version: entry.and_then(|entry| entry.version).filter(|version| !version.is_empty()) }
        });
        AgentProfileService::new(AgentProfileServiceOptions {
            homes: Some(agent_profile_homes.clone()),
            imports: Some(agent_profile_imports.clone()),
            // `opencode serve` caches its global config for its whole life: after an OpenCode write the host recycles its idle servers so
            // the next turn reads the new config.
            after_write: Some(Rc::new(move |agent| {
                let chat = (agent == AgentProfileAgentId::Opencode).then(|| chat.clone());
                Box::pin(async move {
                    if let Some(chat) = chat {
                        chat.recycle_idle_open_code_servers(None).await;
                    }
                    Ok(())
                })
            })),
            logger: Some(logger.clone()),
            ..AgentProfileServiceOptions::new(
                adapters,
                agent_info,
                create_profile_converter(ProfileConverterOptions { temp_root: config_pkg::agent_profile_imports_dir(&base) }),
            )
        })
    };
    let _ = agent_profile_late.set(agent_profile.clone());
    publish_agent_profile_events(&agent_profile, publisher.clone());

    // Orquester-owned per-session Agent Profiles. The preparation lifecycle builds each profile's prepared dirs (per agent, per account for
    // Codex) in the background and answers launches; it re-prepares on profile changes and on Global config changes seen by Agent config's
    // watcher.
    let session_profile_store = SessionProfileStore::new(SessionProfileStoreOptions { appdir: base.clone(), now: None, new_id: None });
    let managed_home = {
        let accounts = agent_accounts.clone();
        move |agent: SessionProfileAgentId, account_id: &str| {
            accounts
                .get_record(account_id)
                .filter(|record| record.agent.as_str() == agent.as_str())
                .map(|_| accounts.home_path(agent.as_str(), account_id))
        }
    };
    let session_profile_lifecycle = {
        let (defaults, versions, detections) = (agent_accounts.clone(), registry.clone(), registry.clone());
        SessionProfileLifecycle::new(SessionProfileLifecycleOptions {
            default_account_id: Some(Rc::new(move |agent| {
                let defaults = defaults.list().defaults;
                match agent {
                    SessionProfileAgentId::Claude => defaults.claude,
                    SessionProfileAgentId::Codex => defaults.codex,
                    SessionProfileAgentId::Grok => defaults.grok,
                    SessionProfileAgentId::Opencode => None,
                }
            })),
            // Read per call: an install or update from Settings > Agents patches the entry in place.
            cli_version: Some(Rc::new(move |agent| versions.get(agent.as_str()).and_then(|entry| entry.version))),
            cli_version_detected: Some(Rc::new(move |agent| detections.version_detected(agent.as_str()))),
            // Preparers that run the CLI (Codex seeds its profile home's state DB).
            cli_bin: Some(resolved_bin),
            // The prepared versions the agent host's live sessions (and starts in flight) launched from: the GC never removes one. It rejects
            // when the host cannot say, and that GC pass then removes nothing; the lifecycle collects again whenever a host becomes healthy.
            leases: Some(agent_chat.clone()),
            logger: Some(Rc::new(ConsoleLog)),
            ..SessionProfileLifecycleOptions::new(
                base.clone(),
                session_profile_store.clone(),
                agent_profile_homes.clone(),
                Rc::new(managed_home.clone()),
            )
        })
    };
    // Filling profiles: Import from Global through Agent config (copies; Global is never written), git / zip / md scans through Agent
    // config's import store, copies between profiles, marketplace plugins, export and import of a profile.
    let session_profile_imports = SessionProfileImports::new(SessionProfileImportsOptions::new(
        session_profile_store.clone(),
        agent_profile.clone(),
        agent_profile_imports.clone(),
        config_pkg::agent_profile_imports_dir(&base),
    ));
    let session_profiles = SessionProfileService::new(SessionProfileServiceOptions {
        prepare_status: Some(session_profile_lifecycle.prepare_status_source()),
        imports: Some(session_profile_imports),
        ..SessionProfileServiceOptions::new(session_profile_store.clone())
    });
    if let Err(error) = session_profiles.init().await {
        console::error(&format!("Agent Profiles: preparing the store failed {error:?}"));
    }
    publish_session_profile_events(&session_profiles, publisher.clone());
    publish_session_profile_prepare_events(&session_profile_lifecycle, publisher.clone());
    session_profile_lifecycle.attach(&session_profiles.events);
    {
        let lifecycle = session_profile_lifecycle.clone();
        agent_profile.lifecycle.files_changed.on(move |agent| lifecycle.global_config_changed(*agent));
    }
    // Staging cleanup and the scan of prepared dirs; stale ones re-prepare in the background.
    if let Err(error) = session_profile_lifecycle.start().await {
        console::error(&format!("Agent Profiles: starting preparation failed {error:?}"));
    }
    // Chat launches with a profile get the current prepared version, its manifest section and the agent's launch contribution over the
    // account's launch. A deleted profile's fallback notice names it from the store; the live ids feed workflow validation.
    let session_profile_names = SessionProfileNames::new();
    session_profile_names.track(session_profiles.clone()).detach();
    let _ = workflow_profiles.set(session_profile_names);
    agent_chat.set_session_profiles(ChatSessionProfiles {
        resolve: create_profile_launch_resolver(ProfileLaunchResolverOptions {
            lifecycle: session_profile_lifecycle.clone(),
            account_home: {
                let homes = agent_profile_homes;
                Some(Rc::new(move |agent, account_id| match account_id {
                    None => Some(match agent {
                        SessionProfileAgentId::Claude => homes.claude_dir.clone(),
                        SessionProfileAgentId::Codex => homes.codex_home.clone(),
                        SessionProfileAgentId::Grok => homes.grok_home.clone(),
                        SessionProfileAgentId::Opencode => homes.opencode_dir.clone(),
                    }),
                    Some(account_id) => managed_home(agent, account_id),
                }))
            },
        }),
        profile_name: {
            let profiles = session_profiles.clone();
            Some(Rc::new(move |profile_id| {
                let profiles = profiles.clone();
                Box::pin(async move { Ok(profiles.deleted_name(&profile_id).await) })
            }))
        },
        catalog: {
            let profiles = session_profiles.clone();
            Some(Rc::new(move |profile_id, agent| {
                let profiles = profiles.clone();
                Box::pin(async move {
                    let SessionProfileComposerCatalog { slash_commands, skills } = profiles.composer_catalog(&profile_id, agent).await?;
                    Ok(ProfileCatalog { slash_commands, skills })
                })
            }))
        },
    });

    // The workflow runtime: the engine with every block executor, the agent block and its account preview, the scheduler and the git
    // poller, and the ONE summary builder. Built here, started once the unix app exists. Usage is read synchronously by account selection:
    // the service's latest reading, kept current.
    let workflow_usage = Rc::new(LatestUsage::default());
    let workflow_usage_seen = Rc::new(Cell::new(false));
    {
        let (seen, latest) = (workflow_usage_seen.clone(), workflow_usage.clone());
        usage.events.changed.on(move |reading| {
            seen.set(true);
            *latest.0.borrow_mut() = reading.clone();
        });
    }
    // The service started above: take what it already holds (no recompute), unless a change beat us.
    let cached_usage = usage.snapshot(false).await;
    if !workflow_usage_seen.get() {
        *workflow_usage.0.borrow_mut() = cached_usage;
    }
    let account_list: Rc<dyn AccountsReader> = Rc::new(AccountList(agent_accounts.clone()));
    let workflow_tmp = join(&[&base, "tmp"]);
    let _ = fs::mkdir(&workflow_tmp, MkdirOptions { recursive: true, ..Default::default() }).await;
    let workflow_daemon = create_workflow_daemon(WorkflowDaemonDeps {
        service: workflows.clone(),
        secrets: workflow_secrets.clone(),
        run_store: workflow_runs.clone(),
        state: workflow_state.clone(),
        broadcaster: publisher.clone(),
        usage: workflow_usage.clone(),
        accounts: account_list.clone(),
        git: git.clone(),
        git_remote: accounts.clone(),
        read_workspace_meta: {
            let file = resolved.workspaces_meta_file.clone();
            Rc::new(move |workspace| {
                let file = file.clone();
                Box::pin(async move { Ok(read_workspaces_meta(&file).await.workspaces.into_iter().find(|meta| meta.name == workspace)) })
            })
        },
        saved_prompts: {
            let saved_prompts = saved_prompts.clone();
            Rc::new(move |id| saved_prompts.get(id).map(|prompt| SavedPromptBody { body: prompt.body, title: prompt.title }))
        },
        workspaces_dir: workspaces_dir.clone(),
        fs_root: fs_root.clone(),
        appdir_tmp: Some(workflow_tmp),
        push: Some(push.clone()),
        logger: console_workflow_logger(),
        // A box project's shell and code blocks run in its box.
        box_sandbox: Some(boxes.workflow_sandbox.clone()),
    });
    let _ = workflow_catalog.set(workflow_daemon.validation_catalog.clone());
    let adapter_of: Rc<dyn Fn(&str) -> Option<AgentAdapterId>> = {
        let registry = registry.clone();
        Rc::new(move |ref_id| registry.get(ref_id).and_then(|entry| entry.chat).map(|chat| chat.adapter))
    };
    // Usage-limit recovery for interactive chats: the host's per-thread limit notice → the chat's recovery state, the resume at the reset
    // and the opt-in account failover. It shares the workflows' cooldown store, usage reading and accounts, so chats and workflows agree on
    // which accounts are spent. The tab records are loaded: `start` rebuilds every persisted schedule; its sends wait for the daemon's own
    // API.
    let limit_recovery = {
        let file = resolved.app_config_file.clone();
        ChatLimitRecovery::new(LimitRecoveryOptions {
            chat: agent_chat.chat.clone(),
            cooldowns: create_cooldown_store(workflow_state.clone(), real_clock()),
            usage: workflow_usage.clone(),
            accounts: account_list.clone(),
            prefs: Rc::new(move || {
                let file = file.clone();
                Box::pin(async move {
                    let agents = read_app_config_file(&file).await.agents;
                    Ok(LimitRecoveryPrefs { auto_resume: agents.auto_resume_limited_chats, switch_account: agents.switch_account_on_usage_limit })
                })
            }),
            adapter_of: adapter_of.clone(),
            clock: real_clock(),
            logger: Some(logger.clone()),
            retry_ms: None,
            settle_timeout_ms: None,
        })
    };
    {
        let limit_recovery = limit_recovery.clone();
        agent_chat.set_usage_limit_notice_listener(Rc::new(move |thread_id, notice| {
            limit_recovery.on_notice(thread_id, notice);
            Ok(())
        }));
    }
    limit_recovery.start();
    // Switching a busy chat's account runs stop → settle → switch → continue, persisted on the tab record before each step, so `start`
    // finishes (or abandons) a switch a restart cut short once the API is bound below.
    let busy_switch = {
        let (switching, noticing) = (agent_chat.clone(), agent_chat.clone());
        ChatBusySwitch::new(BusySwitchOptions {
            chat: agent_chat.chat.clone(),
            switch_account: Rc::new(move |id, input| {
                let agent_chat = switching.clone();
                Box::pin(async move { agent_chat.switch_account_now(&id, input).await })
            }),
            append_notice: Rc::new(move |id, input| {
                let agent_chat = noticing.clone();
                Box::pin(async move {
                    let BusySwitchNotice { command_id, summary, detail } = input;
                    agent_chat.append_timeline_notice(&id, AppendThreadNoticeRequest { command_id, summary, detail: Some(detail) }).await;
                })
            }),
            adapter_of: adapter_of.clone(),
            clock: real_clock(),
            logger: Some(logger.clone()),
            settle_timeout_ms: None,
            retry_ms: None,
        })
    };
    agent_chat.set_busy_switch(busy_switch.clone());
    busy_switch.start();
    // Scheduled prompts: persisted on the tab records, so `start` re-arms every one; their sends wait for the daemon's own API.
    let scheduled_prompts = ChatScheduledPrompts::new(ScheduledPromptsOptions {
        logger: Some(logger.clone()),
        ..ScheduledPromptsOptions::new(agent_chat.chat.clone(), real_clock())
    });
    scheduled_prompts.start();
    // Idle Claude compaction: each open chat's prompt-cache candidate → a `/compact` two minutes before the cache expires, when the setting
    // says so. Nothing persisted: the first poll after a restart re-arms from the logs.
    let idle_compaction = {
        let file = resolved.app_config_file.clone();
        ChatIdleCompaction::new(IdleCompactionOptions {
            chat: agent_chat.chat.clone(),
            prefs: Rc::new(move || {
                let file = file.clone();
                Box::pin(async move { Ok(read_app_config_file(&file).await.agents) })
            }),
            adapter_of,
            clock: real_clock(),
            logger: Some(logger.clone()),
        })
    };
    {
        let idle_compaction = idle_compaction.clone();
        agent_chat.set_idle_compaction_listener(Rc::new(move |thread_id, candidate| {
            idle_compaction.on_candidate(thread_id, candidate);
            Ok(())
        }));
    }
    idle_compaction.start();
    publish_workflow_events(WorkflowEventsInput {
        service: &workflows,
        secrets: Some(&workflow_secrets),
        // The runtime's view of the bus: its trigger-state watcher notes every row that goes out.
        broadcaster: workflow_daemon.events.clone(),
        // The builder itself, never the one that delegates to the engine, which calls this builder.
        summarize: {
            let workflow_daemon = workflow_daemon.clone();
            Rc::new(move |workflow| Ok(workflow_daemon.summarize(workflow)))
        },
    });

    // Server-side browser tabs (Design Mode).
    let browsers = BrowserManager::new(BrowserManagerOptions {
        index_file: resolved.browsers_index_file.clone(),
        profiles_dir: resolved.browser_profiles_dir.clone(),
        resolve_chromium,
        remote_chrome: None,
    });
    browsers.load().await;
    forward(&browsers.lifecycle.created, &broadcaster, "browser", "browser.created");
    forward(&browsers.lifecycle.updated, &broadcaster, "browser", "browser.updated");
    forward(&browsers.lifecycle.closed, &broadcaster, "browser", "browser.closed");

    // Desktop tabs: virtual X displays in tmux service sessions on the sessions' tmux server, so they outlive the daemon like terminals do.
    let desktop_host = DesktopHostProbe::new(DesktopHostProbeOptions { path: None, apt: None, voxl: Some(voxl_status.clone()) });
    let desktop_audio = DesktopAudioHub::new(DesktopAudioHubOptions {
        ffmpeg_path: resolve_tool("ffmpeg", None),
        log: Some(Rc::new(warn_with_error)),
        ..Default::default()
    });
    let desktops = {
        let (probed, installed) = (desktop_host.clone(), desktop_host);
        let status: HostStatusFn = Rc::new(move || {
            let host = probed.clone();
            Box::pin(async move { host.status().await })
        });
        DesktopManager::new(DesktopManagerOptions {
            install_host: Some(Rc::new(move || {
                let install = installed.install();
                Box::pin(install)
            })),
            audio: Some(desktop_audio.clone()),
            // Desktops of Linux box projects run in their VM.
            boxes: Some(boxes.desktops.clone()),
            // Agents' screenshots, input and waits.
            open_automation: Some(Rc::new(|target| Box::pin(open_desktop_automation(target)))),
            encode_screenshot: Some(Rc::new(|capture, max_size| Box::pin(encode_desktop_screenshot(capture, Some(max_size))))),
            voxl_status: Some(voxl_status),
            ..DesktopManagerOptions::new(base.clone(), resolved.desktops_index_file.clone(), tmux.clone(), status)
        })
    };
    desktops.load().await;
    forward(&desktops.events.created, &broadcaster, DESKTOP_CHANNEL, "desktop.created");
    forward(&desktops.events.updated, &broadcaster, DESKTOP_CHANNEL, "desktop.updated");
    forward(&desktops.events.closed, &broadcaster, DESKTOP_CHANNEL, "desktop.closed");
    forward(&desktops.events.windows, &broadcaster, DESKTOP_CHANNEL, "desktop.windows");
    forward(&desktops.events.action, &broadcaster, DESKTOP_CHANNEL, "desktop.action");
    if let Err(error) = desktops.reattach().await {
        console::error(&format!("Desktop reattach failed {error:?}"));
    }

    // Dev-server URL suggestions: fed from every session's PTY output.
    let url_watcher = Rc::new(UrlWatcher::new());
    {
        let (listed, url_watcher) = (sessions.clone(), url_watcher.clone());
        sessions.lifecycle().output.on(move |output| {
            if let Some(summary) = listed.get(&output.id).filter(|summary| !summary.project_path.is_empty()) {
                url_watcher.ingest(&summary.project_path, &output.data);
            }
        });
    }

    // The Grok and Codex accounts' device-code links and the Claude account's sign-in link: a granted link becomes a managed account.
    let import_account: Rc<dyn Fn(String) -> LocalBoxFuture<'static, Result<()>>> = {
        let accounts = agent_accounts.clone();
        Rc::new(move |content| {
            let accounts = accounts.clone();
            Box::pin(async move {
                let input = ImportAccountInput { content: Some(content), ..Default::default() };
                accounts.import_account(input, ImportAccountIdentity::default()).await.map(drop)
            })
        })
    };
    let grok_device_link = DeviceLinkService::new(DeviceLinkOptions {
        name: "Grok".into(),
        auth: Rc::new(HttpGrokDeviceAuth),
        credential: Rc::new(|tokens| grok_auth_json_from_device_tokens(tokens, now_ms())),
        import_account: import_account.clone(),
    });
    forward(&grok_device_link.events, &broadcaster, "agent-accounts", "grok-link.changed");
    let codex_device_link = DeviceLinkService::new(DeviceLinkOptions {
        name: "Codex".into(),
        auth: Rc::new(HttpCodexDeviceAuth),
        credential: Rc::new(|tokens| Ok(codex_auth_json_from_device_tokens(tokens, now_ms()))),
        import_account,
    });
    forward(&codex_device_link.events, &broadcaster, "agent-accounts", "codex-link.changed");
    let claude_oauth_link = {
        let accounts = agent_accounts.clone();
        ClaudeOAuthLinkService::new(ClaudeOAuthLinkOptions {
            import_account: Rc::new(move |content, identity| {
                let accounts = accounts.clone();
                Box::pin(async move { accounts.import_account(ImportAccountInput { content: Some(content), ..Default::default() }, identity).await })
            }),
        })
    };
    forward(&claude_oauth_link.events, &broadcaster, "agent-accounts", "claude-link.changed");
    // `request_secret` cards: in memory only, values handed straight to the waiting session-tool call.
    let secret_requests = {
        let (broadcaster, agent_chat) = (broadcaster.clone(), agent_chat.clone());
        SecretRequestRegistry::new(SecretRequestRegistryOptions {
            publish: Rc::new(move |payload| broadcaster.publish("sessions", SECRET_REQUEST_EVENT_TYPE, to_value(&payload))),
            // A pending card is a pending question for the tab, the Attention Center and push.
            on_change: Some(Rc::new(move |thread_id| agent_chat.secret_requests_changed(thread_id))),
        })
    };
    // The Knowledge Graph plugin: the server's knowledge graphs for agent chats. Built here, started below once the daemon's in-process API
    // exists; while the plugin is off nothing of it is read, indexed or loaded.
    let knowledge = {
        let (chat, changes) = (agent_chat.chat.clone(), session_profiles.clone());
        let linking = {
            let (services, accounts, usage) = (services_late.clone(), account_list, workflow_usage.clone());
            let (state, profiles, base) = (workflow_state.clone(), session_profiles.clone(), base.clone());
            // Linking (built per graph when it first opens): the myKG run queue, answered by unattended Claude Code chats it starts through
            // the daemon's own API with the workflow Agent block's account selection, failover and shared cooldowns. The graphs share one
            // turn, so one of them does LLM work at a time.
            move |ports: KnowledgeLinkingFactoryPorts| -> Result<Rc<dyn KnowledgeLinking>> {
                let api = services.get().and_then(|services| services.internal_api.borrow().clone());
                let api = api.ok_or_else(|| Error::new("the daemon's in-process API does not exist yet"))?;
                let KnowledgeLinkingFactoryPorts { graph_id: _, graph_dir, turn, system_prompt_for, store, graph, runtime, settings, graph_view, round_tasks } =
                    ports;
                let (worker_settings, profiles) = (settings.clone(), profiles.clone());
                let workers = create_daemon_worker_sessions(DaemonWorkerSessionsDeps {
                    api,
                    accounts: accounts.clone(),
                    usage: usage.clone(),
                    cooldowns: create_cooldown_store(state.clone(), real_clock()),
                    clock: real_clock(),
                    settings: Rc::new(move || worker_settings.get()),
                    work_dir: config_pkg::knowledge_workers_dir(&base),
                    ensure_profile: Rc::new(move || {
                        let profiles = profiles.clone();
                        Box::pin(async move { ensure_knowledge_indexer_profile(&*profiles).await })
                    }),
                });
                Ok(KnowledgeLinkingService::new(KnowledgeLinkingOptions {
                    graph_dir: Some(graph_dir),
                    turn: Some(turn),
                    system_prompt_for,
                    logger: Some(Rc::new(ConsoleLog)),
                    graph_view: Some(graph_view),
                    round_tasks,
                    ..KnowledgeLinkingOptions::new(base.clone(), runtime, settings, store, graph, workers, real_clock())
                }))
            }
        };
        KnowledgeService::new(KnowledgeServiceOptions {
            on_profile_change: Some(Rc::new(move |listener| {
                let on_deleted = listener.clone();
                let changed = changes.events.changed.on(move |payload| listener(&payload.profile_id));
                let deleted = changes.events.deleted.on(move |payload| on_deleted(&payload.profile_id));
                Subscription::new(move || {
                    changed.off();
                    deleted.off();
                })
            })),
            linking: Some(Rc::new(linking)),
            tools_changed: Some(tools_changed),
            logger: Some(logger.clone()),
            ..KnowledgeServiceOptions::new(
                base.clone(),
                plugins.clone(),
                agent_accounts.clone(),
                // The tab is the record of a chat's profile: a chat whose profile was deleted reads none (Global) once its next start fell
                // back; its owner says whether it is an indexing session.
                Rc::new(move |session_id| {
                    chat.get(session_id).map(|tab| KnowledgeSessionInfo { profile_id: tab.profile_id.flatten(), owner: tab.owner })
                }),
                session_profile_store,
                publisher.clone(),
            )
        })
    };
    // The remote transport's sessions and API tokens. Bound to the password at boot: a hash changed while the daemon was down signs every
    // device out.
    let auth_sessions =
        AuthSessionStore::new(AuthSessionStoreOptions { file: Some(config_pkg::auth_sessions_path(&base)), now: None, logger: Some(logger.clone()) });
    auth_sessions.load().await;
    let password_hash = config.borrow().transports.http.password_hash.clone();
    auth_sessions.sync_password(password_hash.as_deref()).await;
    // The login second factor: absent file → off; a file it cannot use → on and unusable (fail closed).
    let second_factor = SecondFactorStore::new(SecondFactorStoreOptions {
        file: Some(config_pkg::auth_second_factor_path(&base)),
        now: None,
        logger: Some(logger.clone()),
    });
    second_factor.load().await;
    // Device simulators: the device service exists while the plugin is on. Chats are read from their tab records (a failed reattach releases
    // nothing).
    let devices = {
        let (boxes, machines, reattached) = (boxes.clone(), machines.clone(), reattached.clone());
        let (titles, projects, tabs) = (agent_chat.chat.clone(), agent_chat.chat.clone(), agent_chat.chat.clone());
        create_daemon_devices(DaemonDevicesDeps {
            base_dir: base.clone(),
            env: env.clone(),
            plugins: plugins.clone(),
            broadcaster: publisher.clone(),
            boxes: Rc::new(move || Some(DaemonDevicesBoxes::from(&*boxes))),
            thread_title: Rc::new(move |id| titles.get(id).map(|tab| tab.title)),
            thread_project: Rc::new(move |id| projects.get(id).map(|tab| tab.project_path).filter(|path| !path.is_empty())),
            thread_exists: Rc::new(move |id| !reattached.get() || tabs.has(id)),
            // Hidden machines and machines with Device simulators off are never device hosts.
            machine_access: Some(Rc::new(move || Some(machines.access.clone()))),
            logger: logger.clone(),
            factories: None,
            actions: None,
            idle_timer: None,
        })
    };
    // GPT Image: generate_image on a connected Codex account's ChatGPT plan, while the plugin is on. Its logins are read and renewed through
    // the accounts service only.
    let gpt_image = GptImageService::new(GptImageServiceDeps {
        logger: Some(logger.clone()),
        ..GptImageServiceDeps::new(plugins.clone(), agent_accounts.clone(), fs_root.clone())
    });
    // Host storage: one scan service for both transports (one gdu scan at a time, the nightly schedule) and the action guard its tree query
    // and the delete/rename/download routes share. The guard canonicalises its paths once, here.
    let storage_scans = {
        let broadcaster = broadcaster.clone();
        StorageScanService::new(StorageScanServiceOptions {
            base_dir: base.clone(),
            publish: Some(Rc::new(move |channel, r#type, payload| broadcaster.publish(channel, r#type, payload))),
            logger: Some(logger.clone()),
            ..Default::default()
        })
    };
    let gdu_at_boot = resolve_gdu_binary(&base).and_then(|bin| fs::sync::realpath(&bin).ok()).map(|bin| dirname(&bin));
    let storage_guard = create_storage_guard(StorageGuardConfig {
        root_dir: "/".into(),
        mount_points: Rc::new(|| read_mount_points(None)),
        appdir: base.clone(),
        home_dir: userhome.clone(),
        workspaces_dir: workspaces_dir.clone(),
        fs_root: fs_root.clone(),
        daemon_checkout_dir: daemon_repo_root().unwrap_or_else(|| resolve(&[&rt::assets::path(""), "../../.."])),
        tool_dirs: std::iter::once("/opt/orquester-tools".to_owned()).chain(gdu_at_boot).collect(),
        secret_paths: Some(vec!["/etc/orquester".into()]),
    });
    let speech = SpeechEngine::new(&config_pkg::speech_models_dir(&base));
    let services = Rc::new(Services {
        speech: Some(speech.clone()),
        build_info: Some(build_info.clone()),
        auth_sessions: Some(auth_sessions),
        second_factor: Some(second_factor),
        auth_logger: None,
        secret_requests: Some(secret_requests.clone()),
        registry: Some(registry),
        sessions: Some(sessions.clone()),
        grok_device_link: Some(grok_device_link),
        codex_device_link: Some(codex_device_link),
        claude_oauth_link: Some(claude_oauth_link),
        accounts: Some(accounts),
        git: Some(git),
        git_watcher: Some(git_watcher.clone()),
        todos: Some(todos),
        recent_projects: Some(recent_projects),
        saved_prompts: Some(saved_prompts),
        composer_drafts: Some(composer_drafts.clone()),
        repo_identities: Some(repo_identities),
        github_links: Some(github_links),
        usage: Some(usage.clone()),
        usage_tokens: Some(usage_tokens),
        chat_thread_usage: Some(chat_thread_usage),
        usage_pricing: Some(usage_pricing),
        usage_history: Some(usage_history.clone()),
        subagent_cache_ttl: Some(subagent_cache_ttl),
        push: Some(push),
        broadcaster: Some(broadcaster.clone()),
        agent_accounts: Some(agent_accounts.clone()),
        browsers: Some(browsers.clone()),
        url_watcher: Some(url_watcher),
        agent_chat: Some(agent_chat.clone()),
        plugins: Some(plugins.clone()),
        secret_files: Some(secret_files.clone()),
        secrets: Some(secrets.clone()),
        self_update: Some(self_update.clone()),
        knowledge: Some(knowledge.clone()),
        desktops: Some(desktops.clone()),
        desktop_audio: Some(desktop_audio.clone()),
        agent_profile: Some(agent_profile.clone()),
        session_profiles: Some(session_profiles),
        workflows: Some(workflows.clone()),
        workflow_references: None,
        workflow_secrets: Some(workflow_secrets.clone()),
        workflow_runs: Some(workflow_runs.clone()),
        workflow_engine: RefCell::default(),
        internal_api: RefCell::default(),
        lineage: Some(lineage.clone()),
        limit_recovery: Some(limit_recovery.clone()),
        scheduled_prompts: Some(scheduled_prompts.clone()),
        idle_compaction: Some(idle_compaction.clone()),
        delegate_stops: Some(delegate_stops.clone()),
        workflow_projects: Some(workflow_daemon.runtime.projects.clone()),
        workflow_catalog_ready: {
            let catalog = workflow_daemon.validation_catalog.clone();
            Some(Rc::new(move || {
                let catalog = catalog.clone();
                Box::pin(async move { catalog.ready().await })
            }))
        },
        agent_tools_runtime: RefCell::default(),
        session_tools_refresher: RefCell::default(),
        temporary_box_tools: RefCell::default(),
        agent_ssh: RefCell::default(),
        reload_http: RefCell::default(),
        // The box service, which paths are in box projects, and the rest of the box wiring.
        boxes: Some(boxes.service.clone()),
        box_registry: Some(boxes.registry.clone()),
        box_wiring: Some(boxes.clone()),
        devices: Some(devices.clone()),
        machines: Some(machines.clone()),
        gpt_image: Some(gpt_image.clone()),
        tailnet: Some(tailnet.clone()),
        storage: Some(StorageServices { scans: storage_scans.clone(), guard: storage_guard }),
    });
    let _ = services_late.set(services.clone());
    let internal_api = {
        let services = services.clone();
        move || services.internal_api.borrow().clone()
    };
    // Orquester approval cards (memory only; a journal of open ids resolves a crash's leftovers as cancelled) and `agent-tools.json` (the
    // grants). A pending card is pending user input like a secret card; a closed chat's cards and chat grants go.
    let agent_tools_runtime = {
        let (broadcaster, changed) = (broadcaster.clone(), agent_chat.clone());
        let (tabs, threads) = (agent_chat.chat.clone(), agent_chat.clone());
        create_agent_tools_runtime(AgentToolsRuntimeDeps {
            base_dir: base.clone(),
            publish: Rc::new(move |channel, r#type, payload| broadcaster.publish(channel, r#type, payload)),
            on_approvals_changed: Rc::new(move |thread_id| changed.secret_requests_changed(thread_id)),
            tab: Rc::new(move |id| tabs.get(id).map(|tab| AgentToolsTab::from(&tab))),
            agent_of: Rc::new(move |id| threads.session_tool_thread(id).map(|thread| thread.agent_id.to_string())),
            api: Rc::new(internal_api.clone()),
            project_exists: Some(Rc::new(fs::sync::exists)),
            logger: Some(logger.clone()),
            timeout_ms: None,
        })
    };
    agent_tools_runtime.load().await;
    agent_chat.set_secret_requests(Rc::new(PendingCards { secrets: secret_requests, tools: agent_tools_runtime.clone() }));
    // What a closed chat leaves behind ends with it; a fork's own rollback is not a close.
    let on_chat_closed = |closed: Box<dyn Fn(&str)>| {
        agent_chat.chat.lifecycle.closed.on(move |payload| {
            if payload.rolled_back != Some(true) {
                closed(&payload.id);
            }
        });
    };
    {
        let runtime = agent_tools_runtime.clone();
        on_chat_closed(Box::new(move |id| runtime.thread_closed(id)));
        let drafts = composer_drafts.clone();
        on_chat_closed(Box::new(move |id| drafts.delete(id)));
    }
    *services.agent_tools_runtime.borrow_mut() = Some(agent_tools_runtime.clone());
    // The catalog executor (both transports) asks THIS port for cards and grants. Before this runs no transport serves yet; after the
    // disconnect at stop, cards are refused. Every chat tool is on in every chat: there are no toolsets to resolve.
    let disconnect_executor = connect_executor(&agent_tools_runtime, &executor_ports());
    // Temporary boxes for agent chats: the box MCP tools' daemon side. The box service attaches itself once its records are loaded; until
    // then the box tools are not advertised and answer BOXES_DISABLED. A closed chat's temporary boxes are destroyed.
    let temporary_box_tools = {
        let chat = agent_chat.chat.clone();
        TemporaryBoxTools::new(TemporaryBoxToolsDeps {
            is_chat_open: Some(Rc::new(move |id| chat.has(id))),
            clock: None,
            new_id: None,
            logger: Some(logger.clone()),
        })
    };
    {
        let tools = temporary_box_tools.clone();
        on_chat_closed(Box::new(move |id| tools.chat_closed(id)));
    }
    *services.temporary_box_tools.borrow_mut() = Some(temporary_box_tools.clone());
    *services.agent_ssh.borrow_mut() = Some(boxes.agent_ssh.clone());
    // A closed chat's device leases end (their devices are turned off), its secret runs stop and its shared previews stop being shared.
    {
        let (devices, secrets, tailnet) = (devices.clone(), secrets.clone(), tailnet.clone());
        on_chat_closed(Box::new(move |id| devices.chat_closed(id)));
        on_chat_closed(Box::new(move |id| secrets.chat_closed(id)));
        on_chat_closed(Box::new(move |id| tailnet.chat_closed(id)));
    }
    devices.start().await;
    // GPT Image: follows the plugin switch and the Codex accounts (their plans) from now on.
    gpt_image.start().await;
    // The rest of the box wiring over the session list, browser tabs and chats: the token broker, git auth, the MCP bridge, dev-server
    // forwards, agent chats in boxes, the Template command, and the box tools (connected while the plugin is on).
    let attached = boxes
        .attach(DaemonBoxesAttachment {
            sessions: sessions.clone(),
            browsers: browsers.clone(),
            agent_chat: agent_chat.clone(),
            agent_profile: agent_profile.clone(),
            temporary_box_tools: temporary_box_tools.clone(),
            sessions_loaded: sessions_loaded.clone(),
        })
        .await;
    if let Err(error) = attached {
        console::error(&format!("Box wiring failed {}", error.message()));
    }
    // The chat transport: per-thread manifests for the agent host (every chat tool; no always-Admin one for a workflow-owned chat), pushed to
    // it when a refused launch's denials become known (applied in-session where the provider re-lists, else at the chat's next idle point).
    let session_tools_refresher = {
        let (chat, open) = (agent_chat.clone(), agent_chat.chat.clone());
        let thread = move |id: &str| {
            let tab = chat.chat.get(id)?;
            let info = chat.session_tool_thread(id)?;
            Some(SessionToolsRefreshThread {
                agent_id: SessionToolsAgentId::from_name(info.agent_id.as_str())?,
                home: tab.account_id.filter(|account| !account.is_empty()).unwrap_or_else(|| "system".into()),
                canonical_project_path: Some(if tab.project_path.is_empty() { String::new() } else { canonical_project_path(&tab.project_path) }),
                project_path: tab.project_path,
                // A chat started in a directory inside its project loads the configs down to it too.
                canonical_cwd: (!tab.cwd.is_empty()).then(|| canonical_project_path(&tab.cwd)),
                cwd: Some(tab.cwd).filter(|cwd| !cwd.is_empty()),
                in_box: info.project_box_id.is_some_and(|id| !id.is_empty()),
            })
        };
        let push_to_host: PushToHost = {
            let agent_chat = agent_chat.clone();
            Rc::new(move |id, manifest| Box::pin(push_session_tools(agent_chat.route_deps(), id, manifest)))
        };
        let (box_tools, devices, images) = (temporary_box_tools.clone(), devices.clone(), gpt_image.clone());
        let (machines, tailnet, secrets) = (machines.clone(), tailnet.clone(), secrets.clone());
        SessionToolsRefresher::new(SessionToolsRefreshDeps {
            // The box tools are advertised only while a box can be rented (the lending ones also to a chat in a box).
            boxes_available: Some(Rc::new(move || box_tools.available())),
            // The device tools only while the plugin is on, agents may use devices and a platform is enabled.
            devices_available: Some(Rc::new(move || devices.tools_available())),
            // generate_image only while the plugin is on and a Codex account can make images.
            images_available: Some(Rc::new(move || images.tools_available())),
            // list_machines only while at least one machine is visible to agents.
            machines_available: Some(Rc::new(move || machines.registry.any_agent_visible())),
            // share_preview only while Tailscale on this host can serve HTTPS.
            tailnet_available: Some(Rc::new(move || tailnet.tools_available())),
            // list_secrets and run_with_secrets only while the plugin is on.
            secrets_available: Some(Rc::new(move || secrets.tool_port().is_some())),
            // The Knowledge Graph plugin's view of each chat (on or off, worker or not, what it sees).
            knowledge_for_session: Some(knowledge.knowledge_for_session.clone()),
            logger: Some(logger.clone()),
            ..SessionToolsRefreshDeps::new(
                thread,
                move || open.list(None).into_iter().map(|tab| tab.id).collect(),
                || catalog_for(Audience::Chat),
                internal_api,
                push_to_host,
            )
        })
    };
    {
        let refresher = session_tools_refresher.clone();
        agent_chat.chat.lifecycle.closed.on(move |payload| refresher.forget(&payload.id));
    }
    // When a group of tools comes or goes, every open chat gets its new tool list: boxes become rentable, the device plugin or a platform
    // toggles, a Codex account can make images, Tailscale on this host can serve HTTPS.
    let push_tools: Rc<dyn Fn()> = {
        let refresher = session_tools_refresher.clone();
        Rc::new(move || {
            let refresher = refresher.clone();
            spawn(async move { drop(refresher.refresh().await) }).detach();
        })
    };
    {
        let (boxes_changed, images_changed) = (push_tools.clone(), push_tools.clone());
        temporary_box_tools.on_availability_change(move || boxes_changed());
        devices.on_tools_change(push_tools.clone());
        gpt_image.on_tools_change(move || images_changed());
        tailnet.on_tools_change(push_tools.clone());
    }
    // A changed MCP server config (agent profile) is read afresh by the next manifest.
    let agent_profile_sink = {
        let refresher = session_tools_refresher.clone();
        sink(move |data| {
            // Cheap pre-filter (every bus event passes here), then the check on the parsed event.
            if data.contains(AGENT_PROFILE_CHANNEL)
                && let Ok(event) = json::parse(data)
                && event.get("channel").and_then(Value::as_str) == Some(AGENT_PROFILE_CHANNEL)
            {
                refresher.invalidate_daemon_pointing();
            }
            Ok(())
        })
    };
    broadcaster.add(agent_profile_sink.clone());
    *services.session_tools_refresher.borrow_mut() = Some(session_tools_refresher.clone());

    // The agent host, adopted or spawned AFTER reattach so the chat tab records are already loaded, and before any transport serves.
    // Best-effort: a host failure must not block the daemon (every chat route then answers 503 HOST_UNAVAILABLE).
    let agent_host_started = monotonic_ms();
    if let Err(error) = agent_chat.init().await {
        console::error(&format!("Agent host init failed {error:?}"));
    }
    phases.note("agent host", agent_host_started);
    // The static web build the HTTP transport optionally serves.
    let web_dir = options.web_dir.or_else(|| env.get("ORQUESTER_WEB_DIR").cloned()).filter(|dir| !dir.is_empty());
    let serve_web = web_dir.map(|dir| resolve(&[&cwd, &dir])).filter(|dir| fs::sync::exists(&join(&[dir, "index.html"])));
    let web_fallback_dir = options.web_fallback_dir.or_else(|| env.get("ORQUESTER_WEB_FALLBACK_DIR").cloned()).filter(|dir| !dir.is_empty());
    let web_fallback = match (&serve_web, web_fallback_dir) {
        (Some(live), Some(dir)) => web_fallback_root(live, &resolve(&[&cwd, &dir])),
        _ => None,
    };

    // The local unix socket transport is always present.
    if runtime_platform != "win32" {
        fs::rm(&paths.socket_path, RmOptions { force: true, ..Default::default() }).await?;
    }
    let write_log: LogStream = {
        let log_stream = log_stream.clone();
        Rc::new(move |line| {
            log_stream.write(line);
        })
    };
    let unix_server = create_server(
        config.clone(),
        resolved.clone(),
        client_config.clone(),
        write_log.clone(),
        services.clone(),
        CreateServerOptions::new(ServerMode::Local),
    );
    // A panic ends only its own task: the log says which one.
    rt::spawn({
        let log = unix_server.log().clone();
        async move {
            while let Some(panic) = panics.recv().await {
                log.error(&panic);
            }
        }
    })
    .detach();
    // Reply subscriptions: persisted before posting, delivered through the lineage delivery queue. The router starts and stops with that
    // queue (its `attach_api` below binds both); its routes are SOCKET-ONLY, on the unix app alone.
    let replies = ReplyRouter::new(ReplyRouterOptions {
        logger: Some(logger),
        sessions_loaded: Some(sessions_loaded),
        ..ReplyRouterOptions::new(config_pkg::agent_chat_reply_outbox_file(&base), agent_chat.chat.clone(), lineage.clone())
    });
    replies.load().await;
    lineage.set_delivery_listener(replies.clone());
    delegate_stops.set_listener(replies.clone());
    {
        let chat = agent_chat.chat.clone();
        register_reply_subscription_routes(
            &unix_server,
            ReplySubscriptionRouteDeps {
                replies: Rc::new(move || Some(replies.clone())),
                is_chat_session: Rc::new(move |id| chat.has(id)),
            },
        );
    }
    unix_server.listen(paths.socket_path.as_str()).await?;

    // The daemon's in-process client of its OWN REST API. Bound to the UNIX app on purpose: it is always on and never rebuilt, and it needs
    // no bearer; the HTTP app is hot-reloadable (a reference to it goes stale) and would answer 401. Every route gate the GUI meets applies
    // to the engine through it by construction.
    let api: Rc<dyn DaemonApi> = {
        let (resolved_root, resolved_dir) = (resolved.clone(), resolved.clone());
        let (box_services, listed, device_service, images) = (services.clone(), sessions.clone(), devices.clone(), gpt_image.clone());
        let (desktop_tabs, wakes, secret_runs) = (desktops.clone(), machines.clone(), secrets.clone());
        create_internal_daemon_api(InternalDaemonApiOptions {
            agent_chat: Some(agent_chat.clone()),
            // show_image: the calling chat's attachments and the temp directories its agents write to.
            base_dir: Some(base.clone()),
            // The box MCP tools' streamed operations.
            boxes: Some(temporary_box_tools.clone()),
            // read_file / directory reads of box projects go to the box.
            box_registry: Some(Rc::new(move || box_services.box_registry.clone())),
            // Which accounts a box's chats already use, as the token broker reads them.
            box_sessions: Some(Rc::new(move || {
                let list = listed.list(None);
                list.into_iter().map(|tab| TokenBrokerSession { id: tab.id, project_path: tab.project_path, account_id: tab.account_id }).collect()
            })),
            // The device MCP tools' operations (none while the plugin is off).
            devices: Some(Rc::new(move || device_service.service().map(|service| service as Rc<dyn DeviceToolsPort>))),
            // generate_image's operation (it refuses while the plugin is off).
            gpt_image: Some(Rc::new(move || Some(images.clone()))),
            // desktop_action, abortable by the call.
            desktops: Some(Rc::new(move || Rc::new(DesktopActions(desktop_tabs.clone())))),
            // wake_machine's wake of an Ask-first machine after its card (no route reaches it).
            machines: Some(Rc::new(move || Some(wakes.wake_tools.clone()))),
            // run_with_secrets' runs (none while the plugin is off; no route reaches them).
            secret_runs: Some(Rc::new(move || secret_runs.tool_port())),
            ..InternalDaemonApiOptions::new(
                &unix_server,
                broadcaster.clone(),
                // Read per use: the client lives as long as the daemon, and PUT /api/config/daemon moves both.
                LivePath::live(move || resolved_root.fs_root()),
                LivePath::live(move || resolved_dir.workspaces_dir()),
            )
        })
    };
    *services.internal_api.borrow_mut() = Some(api.clone());

    lineage.attach_api(api.clone());
    // Knowledge Graph: follows the plugin, and with it on opens the knowledge base. Not awaited: opening a large graph takes minutes, and the
    // HTTP transport must not wait for it (callers that need a graph queue behind its opening). Once it is open the chats' manifests are
    // pushed again, so they see its collections.
    {
        let (knowledge, refresher) = (knowledge.clone(), session_tools_refresher.clone());
        spawn(async move {
            let started = monotonic_ms();
            knowledge.start().await;
            console::log(&format!("[boot] knowledge open in {}", boot_seconds(monotonic_ms() - started)));
            refresher.refresh().await;
        })
        .detach();
    }
    limit_recovery.attach_api(api.clone());
    busy_switch.attach_api(api.clone());
    scheduled_prompts.attach_api(api.clone());
    idle_compaction.attach_api(api.clone());
    delegate_stops.attach_api(api.clone());
    // Every chat tool is on in every chat: a provider session the host kept across this boot (launched by an older build, with fewer tools)
    // is handed the current manifest once. The host answers `unchanged` for an equal list.
    push_tools();

    // Attach the workflow engine: after `agent_chat.init()` (a resumed agent block re-enters its watcher against the adopted host) and after
    // the in-process API exists. From then on the workflow routes run, test and cancel through it; before it they answer 503
    // ENGINE_UNAVAILABLE.
    *services.workflow_engine.borrow_mut() = Some(workflow_daemon.runtime.engine.clone());
    // Runs resume and missed schedules fire as the engine starts, and their account selection reads usage at once: let the first reading land
    // first (up to 15 s when it has to be fetched). Only the engine waits for it: the remote transport below starts listening meanwhile.
    let workflows_ready = {
        let (usage, phases, workflow_daemon) = (usage.clone(), phases.clone(), workflow_daemon.clone());
        spawn(async move {
            let usage_started = monotonic_ms();
            usage.when_first_reading(15_000).await;
            phases.note("usage", usage_started);
            let workflows_started = monotonic_ms();
            if let Err(error) = workflow_daemon.start(api).await {
                console::error(&format!("Workflow engine start failed {error:?}"));
            }
            phases.note("workflows", workflows_started);
        })
    };

    let http = Rc::new(HttpTransport {
        config,
        resolved: resolved.clone(),
        client_config,
        log_stream: write_log,
        services: services.clone(),
        serve_web,
        web_fallback,
        listening: http_listening,
        server: RefCell::default(),
    });
    {
        let (http, broadcaster) = (http.clone(), broadcaster.clone());
        *services.reload_http.borrow_mut() = Some(Rc::new(move || {
            let (http, broadcaster) = (http.clone(), broadcaster.clone());
            Box::pin(async move {
                // Clients on the remote transport learn why their connection is about to drop.
                publish_daemon_stopping(&broadcaster, DaemonStoppingReason::HttpRestart);
                http.stop().await;
                if let Err(error) = http.start().await {
                    console::error(&format!("Failed to (re)start HTTP transport {error:?}"));
                }
            })
        }));
    }

    let http_started = monotonic_ms();
    http.start().await?;
    phases.note("http", http_started);
    // Tailnet: the first check now that the HTTP transport listens (adopts or repairs the serve route), then every 30 s.
    tailnet.start().await;
    workflows_ready.await;
    // Agent profile change detection (fs watchers on each installed agent's config), after boot.
    agent_profile.start();
    // Secret files: follows the plugin; while on, watches clones and runs its first reconcile in the background.
    secret_files.start().await;
    // Host storage: kills a gdu a crashed daemon left running, loads the saved scans, arms the nightly scan and publishes the status; storage
    // requests that arrived since the transports listen wait for it.
    if let Err(error) = storage_scans.start().await {
        console::error(&format!("Storage scans start failed {}", error.message()));
    }
    // Self-update: the first check runs in the background; then hourly.
    self_update.start();

    let shutdown = Rc::new(Shutdown {
        broadcaster,
        storage_scans,
        usage,
        self_update,
        live_recompute,
        usage_state,
        usage_history,
        composer_drafts,
        workflow_daemon,
        workflows,
        workflow_secrets,
        workflow_runs,
        workflow_state,
        knowledge,
        devices,
        machines,
        gpt_image,
        tailnet,
        plugins,
        secret_files,
        secrets,
        agent_profile,
        agent_profile_imports,
        agent_accounts,
        session_profile_lifecycle,
        git_watcher,
        sessions,
        delegate_stops,
        lineage,
        limit_recovery,
        busy_switch,
        scheduled_prompts,
        idle_compaction,
        disconnect_executor,
        agent_tools_runtime,
        temporary_box_tools,
        boxes,
        agent_profile_sink,
        session_tools_refresher,
        html_preview,
        agent_chat,
        browsers,
        desktops,
        desktop_audio,
        speech,
        http,
        unix_server,
        log_stream,
    });

    let daemon_id = super::daemon_id();
    let running = match &build_info.commit {
        Some(commit) => format!(" {} ({})", build_info.version.as_deref().unwrap_or("?"), str16::slice(commit, 0, 12)),
        None => String::new(),
    };
    let workspaces = resolved.workspaces_dir();
    console::log(&format!("Orquester daemon{running} {daemon_id} on unix:{} (workspaces: {workspaces})", paths.socket_path));
    console::log(&format!("[boot] ready in {} ({})", boot_seconds(since_process_start()), phases.0.borrow().join(", ")));

    Ok(RunningDaemon {
        daemon_id,
        socket_path: paths.socket_path,
        workspaces_dir: workspaces,
        stop: Rc::new(move || Box::pin(shutdown.clone().run())),
    })
}

/// Hand a thread's new manifest to the agent host. `None`: no healthy host, or one that predates the route (the change then applies at the
/// session's next start).
async fn push_session_tools(route: AgentChatRouteDeps, id: String, manifest: SessionToolsManifest) -> Result<Option<SessionToolsRefreshResponse>> {
    if !(route.is_host_healthy)() {
        return Ok(None);
    }
    let init = HostJsonInit { timeout_ms: Some(SESSION_TOOLS_REFRESH_TIMEOUT_MS) };
    let path = agent_host_routes::session_tools_refresh(&id);
    let body = to_value(&SessionToolsRefreshRequest { manifest });
    let Ok(response) = route.client.json("POST", &path, Some(body), init).await else { return Ok(None) };
    Ok(response.value.filter(|_| response.status == 200).and_then(|value| serde_json::from_value(value).ok()))
}

/// `console.warn(message, error ?? "")`.
fn warn_with_error(message: &str, error: Option<&Error>) {
    match error {
        Some(error) => console::warn(&format!("{message} {error:?}")),
        None => console::warn(&format!("{message} ")),
    }
}

/// Parse `--appdir <path>` or `--appdir=<path>` from CLI args.
pub fn parse_appdir(args: &[String]) -> Option<String> {
    if let Some(value) = args.iter().find_map(|arg| arg.strip_prefix("--appdir=")) {
        return Some(value.to_owned());
    }
    let index = args.iter().position(|arg| arg == "--appdir")?;
    args.get(index + 1).filter(|value| !value.is_empty()).cloned()
}
