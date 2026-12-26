//! Port of apps/daemon/src/boxes/wiring.ts
//!
//! Ephemeral AI VMs in the running daemon: every box module put together over the daemon's own
//! services, in the order `start_daemon` needs them (spec 2026-10-19; module map `README.md`).
//!
//! 1. [`create_daemon_boxes`] — before the session manager exists: the hub, the box service (its
//!    record store is the hub's, through a late reference that breaks the service ↔ hub cycle), the
//!    config sync, the tooling provisioner and the box terminals the session manager wraps.
//! 2. `start()` — right after `PluginsService::start` and before `ISessionManager::reattach`: the box records
//!    load (a reattached box terminal finds its box), the plugin switch is followed.
//! 3. `attach(...)` — once the session list, the browser tabs, the temporary-box tools and the agent
//!    chat exist: the token broker, account lends, dev-server forwards, the agent host's view of box
//!    projects, the MCP bridge, the Template command runner, agent SSH (`agent_ssh/`: the chats'
//!    `orq-<name>` aliases and their proxy socket), and the temporary-box tools (connected only while
//!    the plugin is on, so the box tools are hidden while it is off).
//! 4. Routes, per transport: [`DaemonBoxes::register_routes`].
//! 5. `stop()` at shutdown.
//!
//! The plugin switch gates the boxes: while it is off the hub refuses every box, the reconciler is
//! stopped, nothing is created, the box tools are not advertised and the config watches stop. Box
//! records and the hub stay loaded, so a box project's paths keep routing to its (unreachable) box
//! instead of the empty stub, and a closed chat's temporary boxes are still destroyed.
//!
//! Config sync (spec §8.3): every live project box keeps its managed account homes, and every
//! scope a chat's launch synced, under `BoxConfigSync::watch` from its setup (or the daemon's start,
//! or the plugin's switch-on) until its destroy (`BoxConfigWatches`).
use super::agent_ssh::service::AgentSshLogger;
use super::agent_ssh::{AgentSsh, AgentSshAliasInfo, AgentSshChats, AgentSshDeps, create_machine_ssh_access};
use super::lends::routes::register_account_lend_routes;
use super::lends::service::{AccountLends, AccountLendsDeps, LendSession, has_active_lend};
use super::tooling::provisioner::{BoxToolingProvisionerDeps, BoxToolingProvisionerHandle, create_box_tooling_provisioner};
use async_trait::async_trait;
use fastify::Fastify;
use indexmap::{IndexMap, IndexSet};
use orq_agent_chat_2::agent_chat::box_host_routes::{BoxHostRoutesDeps, register_box_host_routes};
use orq_agent_chat_3::agent_chat::session_router::ChatAwareSessionManager;
use orq_agent_chat_5::agent_chat::service::{AgentChatService, ChatBoxes};
use orq_agent_host_checkpoints_1::plugins::ts_rust::box_tooling::{TsRustToolingPluginOptions, create_ts_rust_tooling_plugin};
use orq_agent_profile_2::agent_profile::service::AgentProfileService;
use orq_api_5::api_pkg::{
    BoxDestroyedReason, BoxErrorCode, BoxProviderId, BoxSummary, CreateSessionRequest, DesktopVoxlStatus, EPHEMERAL_VMS_PLUGIN_ID,
    MachineCapability, PluginId, PluginsResponse, RegistryKind, SessionSummary,
};
use orq_boxes_1::boxes::contracts::{AgentTokenBroker, BoxConfigSync, BoxConnection, BoxHub, BoxRegistry, BoxSyncScope, ProjectLocation, TailscaleKeys};
use orq_boxes_github_1::boxes::broker::broker::{AgentTokenBrokerDeps, TokenBrokerSession, create_agent_token_broker};
use orq_boxes_github_1::boxes::broker::credentials::node_credential_files;
use orq_boxes_github_1::boxes::broker::register::{register_token_broker, register_token_broker_routes};
use orq_boxes_providers_2::boxes::providers::box_providers;
use orq_boxes_remote_1::boxes::remote::browser::box_browsers::{BoxBrowsers, BoxBrowsersDeps};
use orq_boxes_remote_2::boxes::remote::exec::dev_forwards::{BoxDevForwardDeps, BoxDevForwards};
use orq_boxes_remote_2::boxes::remote::exec::git::create_box_git_route_resolver;
use orq_boxes_remote_2::boxes::remote::exec::sandbox::BoxSandboxDeps;
use orq_boxes_remote_2::boxes::remote::exec::stats::{BoxStatsRouteDeps, register_box_stats_route};
use orq_boxes_remote_2::boxes::remote::exec::terminals::{BoxAwareSessionManager, BoxTerminalDeps, BoxTerminalManager, compose_index_contributors};
use orq_boxes_remote_2::boxes::remote::gh_api::{BoxGhAccount, BoxGhApiDeps, box_gh_login, register_box_gh_api};
use orq_boxes_remote_2::boxes::remote::git_auth::{
    BoxGitAccount, BoxGitAuthDeps, WorkspaceAccountFiles, register_box_git_auth, workspace_account_from_files,
};
use orq_boxes_remote_2::boxes::remote::mcp_bridge::{McpBridgeDeps, McpBridgeLogger, register_mcp_bridge};
use orq_boxes_service_1::boxes::github::blacksmith_setup::{BlacksmithSetupDriverOptions, create_blacksmith_setup_driver};
use orq_boxes_service_1::boxes::github::oidc::verify_github_oidc;
use orq_boxes_service_1::boxes::tailscale::keys::{self, TailscaleKeysDeps, create_tailscale_keys};
use orq_boxes_service_1::boxes::tailscale::local::{DaemonHttpAddress, LocalTailscale, LocalTailscaleDeps, create_local_tailscale};
use orq_boxes_service_2::boxes::hub::routes::BoxHubRoutesOptions;
use orq_boxes_service_2::boxes::hub::{
    BoxAgentBuilds, BoxAgentBuildsOptions, BoxHubDeps, BoxHubLogger, BoxHubServer, BoxRecordStore, create_box_agent_builds, create_box_hub,
    register_box_hub_routes,
};
use orq_boxes_service_2::boxes::remote::desktop::{BoxDesktops, BoxDesktopsDeps};
use orq_boxes_service_2::boxes::remote::gui::types::{BoxGuiInstallerDeps, box_browser_installer};
use orq_boxes_service_2::boxes::remote::gui::{BoxGuiInstaller, create_box_gui_installer};
use orq_boxes_service_2::boxes::service::daemon_wiring::{DaemonBoxHost, DaemonBoxParts, create_daemon_box_service, managed_agent_homes};
use orq_boxes_service_2::boxes::service::known_hosts::{KnownHostsForBoxOptions, known_hosts_for_box};
use orq_boxes_service_2::boxes::service::mcp_run_in_box::{
    BoxMcpAgentItem, BoxMcpAgentSnapshot, BoxMcpRunInBoxDeps, register_box_mcp_run_in_box_routes,
};
use orq_boxes_service_2::boxes::service::{BoxService, CreateTemporaryBoxRequest, TailscaleCredentials};
use orq_boxes_service_2::machines::ports::MachineSshAccessPort;
use orq_boxes_sync_1::boxes::sync::transcripts::OpencodeSyncOptions;
use orq_boxes_sync_1::boxes::sync::{
    BoxConfigChangeRoutesDeps, BoxConfigSyncOptions, BoxConfigSyncService, BoxConfigWatches, BoxConfigWatchesOptions, BoxTranscriptSyncOptions,
    BoxTranscriptSyncService, box_config_changes_publisher, register_box_config_change_routes,
};
use orq_boxes_temporary_1::boxes::bootstrap::bootstrap::build_bootstrap;
use orq_boxes_temporary_1::boxes::temporary::contract::{CreateTemporaryBoxInput, TemporaryBoxes};
use orq_boxes_temporary_1::boxes::temporary::project_forwards::{ProjectBoxForwards, ProjectBoxForwardsDeps};
use orq_boxes_temporary_1::boxes::temporary::tools::{TemporaryBoxTools, TemporaryBoxesConnection};
use orq_config_3::config_pkg::{StoredBox, agent_accounts_dir, box_mcp_settings_path, box_pending_terminal_kills_path};
use orq_html_preview_1::plugins::plugins_service::PluginsService;
use orq_root_2::browsers::BrowserManager;
use orq_root_3::broadcaster::EventPublisher;
use orq_root_3::git::GitRouteResolver;
use orq_root_4::agent_accounts::AgentAccountsService;
use orq_root_4::boxes::service::errors::BoxError;
use orq_root_4::boxes::service::registry::StoreBoxRegistry;
use orq_root_4::boxes::service::store::BoxRecordMutation;
use orq_root_6::accounts::AccountsService;
use orq_root_6::registry::RegistryService;
use orq_root_6::sessions::{ISessionManager, SessionClosed, SessionIndexContributor};
use rt::console::{Logged, Logger, inspect, inspect_fields};
use rt::events::Subscription;
use rt::{Env, Error, LocalBoxFuture, Result, str16};
use serde_json::{Map, Value};
use std::cell::{OnceCell, RefCell};
use std::rc::{Rc, Weak};

/// POSIX shells a Template command is typed into, in order of preference (it is POSIX shell syntax).
const TEMPLATE_SHELLS: &[&str] = &["bash", "zsh", "sh"];

/// The argument of [`create_daemon_boxes`].
#[derive(Clone)]
pub struct DaemonBoxesDeps {
    /// The appdir base.
    pub base_dir: String,
    /// `<appdir>/daemon/keys`.
    pub keys_dir: String,
    /// The daemon user's home.
    pub home: String,
    pub env: Env,
    /// Where the daemon's HTTP transport listens (`transports.http`; PUT /api/config/daemon moves it).
    pub daemon_http: Rc<dyn Fn() -> DaemonHttpAddress>,
    pub accounts: Rc<AccountsService>,
    pub agent_accounts: Rc<AgentAccountsService>,
    pub plugins: Rc<PluginsService>,
    pub broadcaster: Rc<dyn EventPublisher>,
    /// The agent/shell catalog: shells for box terminals, the OpenCode binary. Only `get` and `list` are used.
    pub catalog: Rc<RegistryService>,
    /// A getter: PUT /api/config/daemon moves it.
    pub workspaces_dir: Rc<dyn Fn() -> String>,
    /// `accounts.json` and `workspaces.json` (git auth of project boxes reads them per request).
    pub accounts_file: String,
    pub workspaces_meta_file: String,
    /// `(file, value)`: atomic JSON write (the daemon's `write_json_file`).
    pub write_json: Rc<dyn Fn(String, Value) -> LocalBoxFuture<'static, Result<()>>>,
    /// The session PATH every terminal gets (MCP servers bridged for box chats start with it).
    pub session_path: Rc<dyn Fn() -> String>,
    /// `log`, `info`, `warn` and `error` are used.
    pub logger: Rc<dyn Logger>,
    /// Installs Chromium and the desktop stack in a Linux box for its project's Browser and Desktop tabs (default: `create_box_gui_installer` from
    /// `remote/gui`; tests pass a fake).
    pub gui_installer: Option<Rc<dyn BoxGuiInstaller>>,
    /// The host's voxl (spec 2026-11-10 §5), copied into VMs for their desktops (absent: VM desktops use RFB).
    pub voxl_status: Option<Rc<dyn Fn() -> LocalBoxFuture<'static, Result<DesktopVoxlStatus>>>>,
    /// Agent SSH: the `agentPrefs.sshConfigInclude` setting (Settings → Agent chat), read at start. Absent: off.
    pub ssh_config_include: Option<Rc<dyn Fn() -> LocalBoxFuture<'static, Result<bool>>>>,
    /// The daemon's one [`LocalTailscale`] (shared with the daemon-level tailnet service); absent: one of its own.
    pub local_tailscale: Option<Rc<dyn LocalTailscale>>,
}

/// What [`DaemonBoxes::attach`] needs once the daemon's session list, browser tabs and chat services exist.
#[derive(Clone)]
pub struct DaemonBoxesAttachment {
    /// The daemon's one session list (PTY, box terminals and chats).
    pub sessions: Rc<ChatAwareSessionManager>,
    pub browsers: Rc<BrowserManager>,
    pub agent_chat: Rc<AgentChatService>,
    /// Only `snapshot` is used.
    pub agent_profile: Rc<AgentProfileService>,
    pub temporary_box_tools: Rc<TemporaryBoxTools>,
    /// False when the session index failed to load: an empty session list then says nothing about any chat.
    pub sessions_loaded: Rc<dyn Fn() -> bool>,
}

/// A box that is (or is being set up to be) in use: not on its way out.
fn is_live_state(state: &str) -> bool {
    matches!(state, "provisioning" | "ready" | "unreachable")
}

/// The Tailscale API credentials of the stored settings (an API token wins over an OAuth client).
fn tailscale_api_credentials(credentials: &TailscaleCredentials) -> Option<keys::TailscaleCredentials> {
    let given = |value: &Option<String>| value.clone().filter(|value| !value.is_empty());
    if let Some(api_token) = given(&credentials.api_token) {
        return Some(keys::TailscaleCredentials::ApiToken { api_token });
    }
    let (oauth_client_id, oauth_client_secret) = (given(&credentials.oauth_client_id)?, given(&credentials.oauth_client_secret)?);
    Some(keys::TailscaleCredentials::OauthClient { oauth_client_id, oauth_client_secret })
}

/// The daemon's log, each line under `[boxes]`. A message is followed by its fields, or by nothing (`fields ?? ""`).
#[derive(Clone)]
struct BoxesLog(Rc<dyn Logger>);
impl BoxesLog {
    fn fields(fields: &[(&str, Logged<'_>)]) -> String {
        if fields.is_empty() { String::new() } else { inspect_fields(fields) }
    }
    fn meta(meta: &Map<String, Value>) -> String {
        if meta.is_empty() { String::new() } else { inspect(&Value::Object(meta.clone())) }
    }
    /// `{ warn: (message, meta) => … }` of a part that takes a function.
    fn warn_with_meta(&self) -> Rc<dyn Fn(&str, &Map<String, Value>)> {
        let log = self.clone();
        Rc::new(move |message, meta| AgentSshLogger::warn(&log, message, meta))
    }
}
impl BoxHubLogger for BoxesLog {
    fn info(&self, message: &str, fields: &[(&str, Logged<'_>)]) {
        self.0.log(&format!("[boxes] {message} {}", Self::fields(fields)));
    }
    fn warn(&self, message: &str, fields: &[(&str, Logged<'_>)]) {
        self.0.warn(&format!("[boxes] {message} {}", Self::fields(fields)));
    }
}
impl AgentSshLogger for BoxesLog {
    fn warn(&self, message: &str, meta: &Map<String, Value>) {
        self.0.warn(&format!("[boxes] {message} {}", Self::meta(meta)));
    }
    fn info(&self, message: &str, meta: &Map<String, Value>) {
        self.0.log(&format!("[boxes] {message} {}", Self::meta(meta)));
    }
}
/// The parts that log a line alone; `info` is not theirs to use.
impl Logger for BoxesLog {
    fn warn(&self, line: &str) {
        self.0.warn(&format!("[boxes] {line}"));
    }
    fn error(&self, line: &str) {
        self.0.error(&format!("[boxes] {line}"));
    }
}

/// The hub reads and updates box records; the service owns them and needs the hub. The service is built before anything can call the hub, and set here.
#[derive(Clone, Default)]
struct ServiceRef(Rc<OnceCell<Weak<BoxService>>>);
impl ServiceRef {
    fn get(&self) -> Option<Rc<BoxService>> {
        self.0.get().and_then(Weak::upgrade)
    }
}

struct ServiceRecords(ServiceRef);
#[async_trait(?Send)]
impl BoxRecordStore for ServiceRecords {
    /// TS throws while there is no service, which nothing can meet: a box gets in only once the service is there.
    fn get(&self, box_id: &str) -> Option<Rc<StoredBox>> {
        self.0.get().and_then(|service| service.records.get(box_id))
    }
    async fn update(&self, box_id: &str, mutate: BoxRecordMutation) -> Result<Rc<StoredBox>> {
        let service = self.0.get().ok_or_else(|| Error::new("The box service is not built yet"))?;
        service.records.update(box_id, mutate).await?.ok_or_else(|| Error::new(format!("There is no box record {box_id}")))
    }
}

/// The registry before the service is built, for the tooling provisioner, which only calls `get`.
struct ServiceRegistry(ServiceRef);
impl ServiceRegistry {
    fn registry(&self) -> Option<Rc<StoreBoxRegistry>> {
        self.0.get().map(|service| service.registry.clone())
    }
}
#[async_trait(?Send)]
impl BoxRegistry for ServiceRegistry {
    fn list(&self) -> Vec<Rc<StoredBox>> {
        self.registry().map(|registry| registry.list()).unwrap_or_default()
    }
    fn get(&self, box_id: &str) -> Option<Rc<StoredBox>> {
        self.registry()?.get(box_id)
    }
    fn summary(&self, box_id: &str) -> Option<BoxSummary> {
        self.registry()?.summary(box_id)
    }
    fn locate(&self, path: &str) -> ProjectLocation {
        self.registry().map_or(ProjectLocation::Host, |registry| registry.locate(path))
    }
    async fn require_connected(&self, path: &str) -> Result<Option<Rc<dyn BoxConnection>>> {
        match self.registry() {
            Some(registry) => registry.require_connected(path).await,
            None => Ok(None),
        }
    }
    fn on_change(&self, listener: Rc<dyn Fn(&str)>) -> Subscription {
        self.registry().map_or_else(|| Subscription::new(|| {}), |registry| registry.on_change(listener))
    }
}

/// The agent chats, known from [`DaemonBoxes::attach`] on.
#[derive(Clone, Default)]
struct Chats(Rc<RefCell<Option<Rc<AgentChatService>>>>);
impl Chats {
    fn get(&self) -> Option<Rc<AgentChatService>> {
        self.0.borrow().clone()
    }
}
impl AgentSshChats for Chats {
    /// Asked only after `chats_loaded()` (before it, every chat counts as open).
    fn is_open(&self, thread_id: &str) -> bool {
        self.get().is_none_or(|agent_chat| agent_chat.chat.has(thread_id))
    }
    fn project_path(&self, thread_id: &str) -> Option<String> {
        self.get()?.chat.get(thread_id).map(|chat| chat.project_path).filter(|path| !path.is_empty())
    }
}

/// The box service as the temporary-box tools see it (`boxes/temporary/contract.rs`).
struct ServiceTemporaryBoxes(Rc<BoxService>);
#[async_trait(?Send)]
impl TemporaryBoxes for ServiceTemporaryBoxes {
    async fn create_temporary_box(&self, input: CreateTemporaryBoxInput) -> Result<BoxSummary> {
        // Machines (tailnet machines spec §4.1): a chat borrows only an owner's machine it may run commands on; a Hidden one is refused exactly like an
        // id that is no free machine (placement.rs).
        if input.provider == Some(BoxProviderId::Byo)
            && let Some(size) = &input.size
            && self.0.machine_access().is_some_and(|access| !access.allows_box(size, MachineCapability::Commands))
        {
            return Err(BoxError::new(409, BoxErrorCode::BoxNotReady, "That machine of yours is in use or not connected right now.").into());
        }
        let CreateTemporaryBoxInput { thread_id, kind, provider, size, region, image, lifetime_minutes, purpose_note } = input;
        let request = CreateTemporaryBoxRequest { thread_id: Some(thread_id), kind, provider, size, region, image, lifetime_minutes, purpose_note };
        self.0.start_temporary_box(request).await
    }
    async fn destroy_box(&self, box_id: &str, reason: BoxDestroyedReason) -> Result<()> {
        if self.0.registry.get(box_id).is_some_and(|record| record.state == "destroyed") {
            return Ok(());
        }
        self.0.destroy_box(box_id, reason, None).await?;
        Ok(())
    }
    fn list(&self) -> Vec<BoxSummary> {
        self.0.registry.summaries()
    }
    fn get(&self, box_id: &str) -> Option<BoxSummary> {
        self.0.registry.summary(box_id)
    }
    fn on_change(&self, listener: Rc<dyn Fn(&str)>) -> Subscription {
        self.0.registry.on_change(listener)
    }
}

/// Every box module put together (see the module doc). Shared as `Rc<DaemonBoxes>`; what is attached later sits in cells of its own.
pub struct DaemonBoxes {
    pub service: Rc<BoxService>,
    /// `service.registry`.
    pub registry: Rc<dyn BoxRegistry>,
    pub hub: Rc<dyn BoxHubServer>,
    pub tooling: Rc<BoxToolingProvisionerHandle>,
    pub config_sync: Rc<BoxConfigSyncService>,
    pub builds: Rc<dyn BoxAgentBuilds>,
    /// Linux VM desktops: the desktop manager's `boxes` option.
    pub desktops: Rc<BoxDesktops>,
    /// The one owner of each box's forward list (`host-tcp` channels): box projects' forwards, and devices' port forwards to a device host.
    pub project_forwards: Rc<ProjectBoxForwards>,
    /// The git route of box projects (`GitService`'s `route`).
    pub git_route: GitRouteResolver,
    /// The workflow engine's box sandbox: this registry, hub and tooling.
    pub workflow_sandbox: BoxSandboxDeps,
    /// Agent SSH: the opt-in `Include` line follows the setting (`PUT /api/config/app`, [`AgentSsh::set_include_enabled`]).
    pub agent_ssh: Rc<AgentSsh>,
    /// Agent SSH for the machines registry: the machine-level aliases of Free-use machines (`machines/ports.rs`).
    pub machine_ssh_access: Rc<dyn MachineSshAccessPort>,
    this: Weak<Self>,
    deps: DaemonBoxesDeps,
    log: BoxesLog,
    gui: Rc<dyn BoxGuiInstaller>,
    gh_api: BoxGhApiDeps,
    watches: Rc<BoxConfigWatches>,
    /// The sync the setup step and the agent host's route use: it keeps every scope it syncs watched.
    watched_sync: Rc<dyn BoxConfigSync>,
    terminals: Rc<BoxTerminalManager>,
    temporary_boxes: Rc<dyn TemporaryBoxes>,
    transcripts: RefCell<Option<Rc<BoxTranscriptSyncService>>>,
    broker: RefCell<Option<Rc<dyn AgentTokenBroker>>>,
    lends: RefCell<Option<Rc<AccountLends>>>,
    forwards: RefCell<Option<Rc<BoxDevForwards>>>,
    box_browsers: RefCell<Option<Rc<BoxBrowsers>>>,
    chats: Chats,
    agent_profile: RefCell<Option<Rc<AgentProfileService>>>,
    temporary_box_tools: RefCell<Option<Rc<TemporaryBoxTools>>>,
    disconnect_tools: RefCell<Option<Subscription>>,
    unsubscribers: RefCell<Vec<Subscription>>,
    /// Boxes whose per-box state (sync baselines, tooling status) was dropped after their destroy.
    forgotten: RefCell<IndexSet<String>>,
    templates_starting: RefCell<IndexSet<String>>,
}
impl DaemonBoxes {
    fn hub(&self) -> Rc<dyn BoxHub> {
        self.hub.clone()
    }

    /// The box tools follow the plugin: connected (advertised) while it is on.
    fn follow_plugin(&self, enabled: bool) {
        if enabled {
            // Build orq-agent now (when no prebuilt one exists) rather than in the first create request.
            let builds = self.builds.clone();
            rt::spawn(async move { _ = builds.current().await }).detach();
            let connected = self.disconnect_tools.borrow().is_some();
            let tools = self.temporary_box_tools.borrow().clone().filter(|_| !connected);
            if let Some(tools) = tools {
                let this = self.this.clone();
                let connected = tools.connect(TemporaryBoxesConnection {
                    boxes: self.temporary_boxes.clone(),
                    hub: self.hub(),
                    registry: Some(self.registry.clone()),
                    project_forwards: Some(self.project_forwards.clone()),
                    browser_runs_in_box: Some(Rc::new(move |project_path| {
                        let browsers = this.upgrade().and_then(|this| this.box_browsers.borrow().clone());
                        browsers.is_some_and(|browsers| browsers.runs_in_box(project_path))
                    })),
                    ssh: Some(self.agent_ssh.clone()),
                });
                self.disconnect_tools.replace(Some(connected));
            }
            for record in self.registry.list() {
                self.keep_config_in_sync(&record.id);
            }
        } else {
            // Off means no box traffic at all: live links drop (the boxes keep running and are let back in when the plugin is turned on again).
            self.hub.disconnect_all("The Ephemeral AI VMs plugin was turned off");
            self.watches.release_all();
            self.drop_tools();
        }
    }
    fn drop_tools(&self) {
        let disconnect = self.disconnect_tools.take();
        if let Some(disconnect) = disconnect {
            disconnect.off();
        }
    }
    fn plugins_changed(&self, response: &PluginsResponse) {
        self.follow_plugin(response.plugins.iter().any(|plugin| plugin.id.as_str() == EPHEMERAL_VMS_PLUGIN_ID && plugin.enabled));
    }

    /// A live project box keeps every managed account home watched (what its setup synced; a chat's launch adds its own scope through `watched_sync`).
    /// Idempotent; the daemon's restart and the plugin's switch-on start them again for boxes that were set up before.
    fn keep_config_in_sync(&self, box_id: &str) {
        let Some(record) = self.registry.get(box_id).filter(|record| record.purpose == "project") else { return };
        if !is_live_state(&record.state) {
            self.watches.release(box_id);
            return;
        }
        // The setup's `config` step starts them.
        if record.state == "provisioning" {
            return;
        }
        for home in managed_agent_homes(&self.deps.agent_accounts) {
            self.watches.keep(box_id, &BoxSyncScope { agent: home.agent.into(), config_roots: vec![home.home], thread_id: None });
        }
    }

    /// A destroyed box: its sync state, tooling status and contributions go.
    fn forget_if_destroyed(&self, record: Option<&StoredBox>, box_id: &str) {
        if !record.is_some_and(|record| is_live_state(&record.state)) {
            self.watches.release(box_id);
        }
        if record.is_some_and(|record| record.state != "destroyed") || !self.forgotten.borrow_mut().insert(box_id.to_owned()) {
            return;
        }
        self.tooling.forget(box_id);
        self.gui.forget(box_id);
        let (config_sync, logger, box_id) = (self.config_sync.clone(), self.deps.logger.clone(), box_id.to_owned());
        rt::spawn(async move {
            if let Err(error) = config_sync.forget_box(&box_id).await {
                logger.warn(&format!("[boxes] Could not drop the sync state of box {box_id} {}", error.message()));
            }
        })
        .detach();
    }

    /// The Template tab's command (spec §8.2 step 5): typed into a new terminal in the project's box the first time the box is ready. The project record
    /// notes the start first, so a restart (or a second change event) never types it twice.
    fn start_template(&self, box_id: &str, sessions: &Rc<ChatAwareSessionManager>) {
        let Some(record) = self.registry.get(box_id).filter(|record| record.state == "ready" && record.purpose == "project") else { return };
        let Some(project) = record.project.clone().flatten() else { return };
        let Some(command) = project.template_command.filter(|_| project.template_started_at.is_none()) else { return };
        let connected = self.hub.get(box_id).is_some_and(|connection| connection.connected());
        if !connected || !self.templates_starting.borrow_mut().insert(box_id.to_owned()) {
            return;
        }
        let (this, box_id, sessions) = (self.this.clone(), box_id.to_owned(), sessions.clone());
        rt::spawn(async move {
            let Some(this) = this.upgrade() else { return };
            if let Err(error) = this.type_template(&box_id, project.path, command, &sessions).await {
                this.deps.logger.warn(&format!("[boxes] Box {box_id}: could not start the Template command {}", error.message()));
            }
            this.templates_starting.borrow_mut().shift_remove(&box_id);
        })
        .detach();
    }
    async fn type_template(&self, box_id: &str, project_path: String, command: String, sessions: &Rc<ChatAwareSessionManager>) -> Result<()> {
        let shells: Vec<_> = self.deps.catalog.list().shells.into_iter().filter(|shell| shell.enabled).collect();
        let preferred = TEMPLATE_SHELLS.iter().find_map(|id| shells.iter().find(|shell| shell.id == *id));
        let Some(shell) = preferred.or(shells.first()) else {
            self.deps.logger.warn(&format!("[boxes] Box {box_id}: no shell is enabled to run the Template command in"));
            return Ok(());
        };
        let at = rt::date::now_iso();
        let started: BoxRecordMutation = Box::new(move |next| {
            if let Some(Some(project)) = &mut next.project {
                project.template_started_at = Some(at);
            }
            Ok(())
        });
        self.service.records.update(box_id, started).await?;
        let request = CreateSessionRequest {
            kind: RegistryKind::Shell,
            ref_id: shell.id.clone(),
            project_path: Some(project_path),
            title: Some("Setup".into()),
            initial_command: Some(command),
            ..Default::default()
        };
        sessions.create(request).await?;
        Ok(())
    }

    /// Wrap the host session manager so box projects' terminals run in their box.
    pub fn wrap_sessions(
        &self,
        create_host: impl FnOnce(Rc<dyn SessionIndexContributor>) -> Rc<dyn ISessionManager>,
        chat_index: Rc<dyn SessionIndexContributor>,
    ) -> Rc<dyn ISessionManager> {
        let host = create_host(compose_index_contributors(vec![chat_index, self.terminals.index_contributor()]));
        BoxAwareSessionManager::new(host, self.terminals.clone(), self.deps.catalog.clone())
    }
    /// A machine-level alias of a paired machine's box as agents type it, for `list_machines`; `None` when it has none.
    pub fn machine_ssh_alias(&self, box_id: &str) -> Option<AgentSshAliasInfo> {
        self.agent_ssh.machine_alias(box_id)
    }
    /// Load the records and follow the plugin switch. Before `ISessionManager::reattach`.
    pub async fn start(&self) {
        self.service.start().await;
        let this = self.this.clone();
        let changed = self.registry.on_change(Rc::new(move |box_id| {
            let Some(this) = this.upgrade() else { return };
            this.forget_if_destroyed(this.registry.get(box_id).as_deref(), box_id);
            this.keep_config_in_sync(box_id);
        }));
        self.unsubscribers.borrow_mut().push(changed);
        let destroyed = self.registry.list().into_iter().filter(|record| record.state == "destroyed").map(|record| record.id.clone());
        self.forgotten.borrow_mut().extend(destroyed);
    }
    /// The token broker, lends, forwards, bridges, agent SSH and the temporary-box tools, over the services that exist now.
    pub async fn attach(&self, attachment: DaemonBoxesAttachment) -> Result<()> {
        let DaemonBoxesAttachment { sessions, browsers, agent_chat, agent_profile, temporary_box_tools, sessions_loaded } = attachment;
        let (deps, logger, hub, registry) = (&self.deps, &self.deps.logger, self.hub(), &self.registry);
        self.chats.0.replace(Some(agent_chat.clone()));
        self.agent_profile.replace(Some(agent_profile));
        self.temporary_box_tools.replace(Some(temporary_box_tools.clone()));
        // A closed chat's temporary boxes are destroyed whatever the plugin switch says (they bill either way).
        temporary_box_tools.set_cleanup(self.temporary_boxes.clone());

        // Sessions in box projects never refresh their account on this host (spec §7).
        let located = registry.clone();
        sessions.set_box_project_predicate(Rc::new(move |path| !matches!(located.locate(path), ProjectLocation::Host)));
        let credential_files = node_credential_files(&agent_accounts_dir(&deps.base_dir));
        let watched = sessions.clone();
        let on_sessions_changed: Rc<dyn Fn(Rc<dyn Fn()>) -> Subscription> = Rc::new(move |listener| {
            let lifecycle = watched.lifecycle();
            let on_summary = |emitter: &rt::events::Emitter<SessionSummary>| {
                let listener = listener.clone();
                emitter.on(move |_| listener())
            };
            let summaries = [on_summary(&lifecycle.created), on_summary(&lifecycle.updated), on_summary(&lifecycle.exited)];
            let closed = lifecycle.closed.on(move |_| listener());
            Subscription::new(move || {
                for subscription in summaries.iter().chain([&closed]) {
                    subscription.off();
                }
            })
        });
        let (listed, pinned, lent) = (sessions.clone(), sessions.clone(), registry.clone());
        let broker = create_agent_token_broker(AgentTokenBrokerDeps {
            accounts: deps.agent_accounts.clone(),
            registry: registry.clone(),
            sessions: Rc::new(move || {
                let session = |SessionSummary { id, project_path, account_id, .. }| TokenBrokerSession { id, project_path, account_id };
                listed.list(None).into_iter().map(session).collect()
            }),
            host_local_account_ids: Rc::new(move || pinned.host_local_account_ids()),
            on_sessions_changed: on_sessions_changed.clone(),
            files: credential_files.clone(),
            is_account_lent: Rc::new(move |box_id, account_id| has_active_lend(lent.get(box_id).as_deref(), account_id, rt::time::now_ms())),
            now: None,
        });
        self.broker.replace(Some(broker.clone()));
        register_token_broker(&*hub, broker.clone());
        // Lends run whatever the plugin switch says: with it off their boxes are away, so nothing is asked, and a lend must still reach its time limit.
        // Only new ones need it on.
        let (listed, chats) = (sessions.clone(), agent_chat.clone());
        let (enabled, published) = (Rc::downgrade(&self.service), Rc::downgrade(&self.service));
        let lends = AccountLends::new(AccountLendsDeps {
            base_dir: deps.base_dir.clone(),
            accounts: deps.agent_accounts.clone(),
            records: self.service.records.clone(),
            registry: registry.clone(),
            hub: hub.clone(),
            broker,
            files: credential_files,
            sessions: Rc::new(move || listed.list(None).into_iter().map(LendSession::from).collect()),
            on_sessions_changed,
            sessions_loaded: sessions_loaded.clone(),
            chat_open: Rc::new(move |thread_id| chats.chat.has(thread_id)),
            enabled: Rc::new(move || enabled.upgrade().is_some_and(|service| service.enabled())),
            publish_changed: Rc::new(move || {
                if let Some(service) = published.upgrade() {
                    service.publish_changed();
                }
            }),
            now: None,
            logger: logger.clone(),
        });
        self.service.registry.set_lend_runtime(lends.runtime_of());
        let (closing, agent_ssh) = (lends.clone(), self.agent_ssh.clone());
        let closed = agent_chat.chat.lifecycle.closed.on(move |SessionClosed { id, rolled_back }| {
            if *rolled_back == Some(true) {
                return;
            }
            closing.chat_closed(id);
            let (agent_ssh, id) = (agent_ssh.clone(), id.clone());
            rt::spawn(async move { agent_ssh.chat_closed(&id).await }).detach();
        });
        self.unsubscribers.borrow_mut().push(closed);
        lends.start().await;
        self.lends.replace(Some(lends));
        let (keys_dir, home) = (deps.keys_dir.clone(), deps.home.clone());
        let auth = BoxGitAuthDeps {
            workspace_account: workspace_account_from_files::<BoxGitAccount>(workspace_account_files(deps)),
            known_hosts: Rc::new(move |host, port| {
                let options = KnownHostsForBoxOptions { keys_dir: keys_dir.clone(), home: home.clone(), host: host.to_owned(), port };
                Box::pin(async move { Ok(known_hosts_for_box(options).await) })
            }),
            logger: Some(self.log.warn_with_meta()),
        };
        register_box_git_auth(&*hub, auth);
        register_box_gh_api(&*hub, self.gh_api.clone());
        let (session_path, home, informed) = (deps.session_path.clone(), deps.home.clone(), self.log.clone());
        let bridge = McpBridgeDeps {
            appdir: deps.base_dir.clone(),
            base_env: Some(Rc::new(move || IndexMap::from([("PATH".to_owned(), session_path()), ("HOME".to_owned(), home.clone())]))),
            logger: McpBridgeLogger {
                info: Some(Rc::new(move |message, detail| AgentSshLogger::info(&informed, message, detail))),
                warn: Some(self.log.warn_with_meta()),
            },
            ..Default::default()
        };
        register_mcp_bridge(&*hub, bridge);

        // Transcripts: built now, after `RegistryService::init`, so OpenCode's resolved binary is known.
        let opencode = deps.catalog.get("opencode").and_then(|entry| entry.resolved_bin).filter(|bin| !bin.is_empty());
        self.transcripts.replace(Some(BoxTranscriptSyncService::new(BoxTranscriptSyncOptions {
            logger: Some(Rc::new(self.log.clone())),
            opencode: opencode.map(|bin| OpencodeSyncOptions { host_command: Some(bin), ..Default::default() }),
            ..BoxTranscriptSyncOptions::new(deps.base_dir.clone(), hub.clone())
        })));

        // Agent chats in box projects run their CLI in the box (spec §8.5).
        agent_chat.set_boxes(ChatBoxes::new(registry.clone(), Some(self.tooling.clone())));

        // Agent SSH: aliases are read back and reconciled, and the proxy socket opens.
        if let Err(error) = self.agent_ssh.start().await {
            logger.warn(&format!("[boxes] Agent SSH did not start {}", error.message()));
        }
        // `start_daemon` awaits the session reattach (which loads the chat tabs) before `attach`: once it succeeded, chats closed while the daemon was
        // down lose their aliases now. If it failed, no chat is taken for closed.
        if sessions_loaded() {
            self.agent_ssh.chats_loaded().await;
        }

        // The Browser tab of a Linux box project runs its Chromium in the box.
        let vm_browsers = BoxBrowsers::new(BoxBrowsersDeps {
            installer: Some(box_browser_installer(self.gui.clone())),
            logger: Some(self.log.warn_with_meta()),
            ..BoxBrowsersDeps::new(registry.clone(), hub.clone())
        });
        self.box_browsers.replace(Some(vm_browsers.clone()));
        let launcher = vm_browsers.clone();
        browsers.set_remote_chrome(Some(Rc::new(move |project_path| launcher.launcher_for(project_path))));
        let (leftover, warned) = (vm_browsers.clone(), logger.clone());
        rt::spawn(async move {
            if let Err(error) = leftover.sweep_connected().await {
                warned.warn(&format!("[boxes] Stopping leftover VM browsers failed {}", error.message()));
            }
        })
        .detach();

        let every_session: Rc<dyn ISessionManager> = sessions.clone();
        let (running, owning) = (vm_browsers.clone(), vm_browsers);
        let forwards = BoxDevForwards::new(BoxDevForwardDeps {
            browser_runs_in_box: Some(Rc::new(move |project_path| running.runs_in_box(project_path))),
            own_ports: Some(Rc::new(move |box_id| owning.own_ports(box_id))),
            logger: Some(self.log.warn_with_meta()),
            ..BoxDevForwardDeps::new(registry.clone(), hub.clone(), Rc::new(every_session), browsers)
        });
        self.forwards.replace(Some(forwards.clone()));
        forwards.restore().await;

        let (this, changed_sessions) = (self.this.clone(), sessions.clone());
        let changed = registry.on_change(Rc::new(move |box_id| {
            if let Some(this) = this.upgrade() {
                this.start_template(box_id, &changed_sessions);
            }
        }));
        let (this, linked_sessions) = (self.this.clone(), sessions.clone());
        let linked = hub.on_connection_change(Rc::new(move |box_id, connected| {
            if let Some(this) = this.upgrade().filter(|_| connected) {
                this.start_template(box_id, &linked_sessions);
            }
        }));
        self.unsubscribers.borrow_mut().extend([changed, linked]);
        for record in registry.list() {
            self.start_template(&record.id, &sessions);
        }

        let this = self.this.clone();
        let switched = deps.plugins.events.on(move |response| {
            if let Some(this) = this.upgrade() {
                this.plugins_changed(response);
            }
        });
        self.unsubscribers.borrow_mut().push(switched);
        self.follow_plugin(self.service.enabled());
        Ok(())
    }
    /// The Browser tab's URL suggestions: box projects get their box's listening ports.
    pub async fn browser_suggestions(&self, project_path: &str, sniffed: Vec<String>) -> Vec<String> {
        let forwards = self.forwards.borrow().clone();
        match forwards {
            Some(forwards) => forwards.suggestions(project_path, &sniffed).await,
            None => sniffed,
        }
    }
    /// Tailnet previews (tailnet machines spec §4.7.4): the host loopback port forwarding to `port` of a box project's box (the dev-server forward,
    /// made on first use); `None` for a host project.
    pub async fn preview_host_port(&self, project_path: &str, port: u16) -> Result<Option<u16>> {
        if matches!(self.registry.locate(project_path), ProjectLocation::Host) {
            return Ok(None);
        }
        let forwards = self.forwards.borrow().clone().ok_or_else(|| Error::new("The project's box forwards aren't set up yet."))?;
        forwards.host_port_for(project_path, port).await.map(Some)
    }
    /// The daemon's workspaces root moved.
    pub fn workspaces_changed(&self) {
        self.tooling.workspaces_changed();
    }
    /// One transport's box routes. The service's own are registered by `create_server` (`BoxService::register_routes`).
    pub fn register_routes(&self, app: &Fastify, mode: DaemonBoxesRouteMode) {
        register_box_config_change_routes(app, BoxConfigChangeRoutesDeps { sync: self.config_sync.clone(), logger: Some(Rc::new(self.log.clone())) });
        register_box_stats_route(app, BoxStatsRouteDeps { registry: self.registry.clone(), hub: self.hub() });
        let this = self.this.clone();
        register_account_lend_routes(app, Rc::new(move || this.upgrade().and_then(|this| this.lends.borrow().clone())));
        let (this, service) = (self.this.clone(), Rc::downgrade(&self.service));
        let run_in_box = BoxMcpRunInBoxDeps {
            file: box_mcp_settings_path(&self.deps.base_dir),
            snapshot: Rc::new(move |agent| {
                let agent_profile = this.upgrade().and_then(|this| this.agent_profile.borrow().clone());
                Box::pin(async move {
                    let Some(agent_profile) = agent_profile else { return Ok(BoxMcpAgentSnapshot::default()) };
                    let snapshot = agent_profile.snapshot(agent).await?;
                    let items = snapshot.items.into_iter().map(|item| BoxMcpAgentItem { kind: item.kind.as_str().into(), name: item.name });
                    Ok(BoxMcpAgentSnapshot { installed: snapshot.installed, items: items.collect() })
                })
            }),
            write_json: self.deps.write_json.clone(),
            enabled: Rc::new(move || service.upgrade().is_some_and(|service| service.enabled())),
            logger: Some(self.deps.logger.clone()),
        };
        register_box_mcp_run_in_box_routes(app, run_in_box);
        if mode == DaemonBoxesRouteMode::Remote {
            // Box-authenticated (BOX_HUB_PUBLIC_ROUTES): boxes dial the remote transport only.
            register_box_hub_routes(app, self.hub.clone(), BoxHubRoutesOptions { pairing: Some(self.service.byo.clone()) });
            return;
        }
        // SOCKET-ONLY: the agent host's token and sync calls (each also checks the host's bearer or the box).
        if let Some(broker) = &*self.broker.borrow() {
            register_token_broker_routes(app, broker.clone());
        }
        if let (Some(chat), Some(transcripts)) = (self.chats.get(), &*self.transcripts.borrow()) {
            let host_routes = BoxHostRoutesDeps {
                authorize_host: Rc::new(move |authorization| chat.authorize_host_request(authorization)),
                sync: self.watched_sync.clone(),
                transcripts: transcripts.clone(),
                logger: Some(self.deps.logger.clone()),
            };
            register_box_host_routes(app, host_routes);
        }
    }
    /// Shutdown. A part that does not stop is logged.
    pub async fn stop(&self) {
        let logger = &self.deps.logger;
        for unsubscribe in self.unsubscribers.take() {
            unsubscribe.off();
        }
        let lends = self.lends.borrow().clone();
        if let Some(lends) = lends {
            lends.stop().await;
        }
        // Box Chromiums end while the links still carry the kill (kill and relaunch, never reattach).
        let browsers = self.box_browsers.borrow().clone();
        if let Some(browsers) = browsers {
            browsers.stop().await;
        }
        self.drop_tools();
        self.agent_ssh.stop().await;
        self.service.stop().await;
        let forwards = self.forwards.borrow().clone();
        if let Some(forwards) = forwards {
            forwards.dispose().await;
        }
        self.project_forwards.dispose();
        self.tooling.stop().await;
        self.watches.release_all();
        if let Err(error) = self.config_sync.close().await {
            logger.warn(&format!("[boxes] Config sync stop failed {}", error.message()));
        }
        self.terminals.dispose();
        self.hub.close().await;
    }
}

rt::string_enum! {
    /// The transport [`DaemonBoxes::register_routes`] is called for.
    pub enum DaemonBoxesRouteMode { Local = "local", Remote = "remote" }
}

fn workspace_account_files(deps: &DaemonBoxesDeps) -> WorkspaceAccountFiles {
    WorkspaceAccountFiles { accounts_file: deps.accounts_file.clone(), workspaces_meta_file: deps.workspaces_meta_file.clone() }
}

/// Build every box module over the daemon's services; nothing runs before [`DaemonBoxes::start`].
pub fn create_daemon_boxes(deps: DaemonBoxesDeps) -> Rc<DaemonBoxes> {
    let log = BoxesLog(deps.logger.clone());
    let hub_logger: Rc<dyn BoxHubLogger> = Rc::new(log.clone());
    let line_logger: Rc<dyn Logger> = Rc::new(log.clone());
    let builds = create_box_agent_builds(BoxAgentBuildsOptions { appdir: deps.base_dir.clone(), logger: Some(hub_logger.clone()), ..Default::default() });
    let gui = deps.gui_installer.clone().unwrap_or_else(|| create_box_gui_installer(BoxGuiInstallerDeps { logger: Some(hub_logger.clone()) }));

    let built = ServiceRef::default();
    let gh_api = BoxGhApiDeps {
        workspace_account: workspace_account_from_files::<BoxGhAccount>(workspace_account_files(&deps)),
        origin: None,
        logger: Some(log.warn_with_meta()),
    };
    let (dialled, on, gh_account) = (built.clone(), built.clone(), gh_api.workspace_account.clone());
    let daemon_urls = move || {
        let Some(service) = dialled.get() else { return Vec::new() };
        let connection = service.settings.connection_settings();
        [connection.public_url, connection.tailscale.daemon_url].into_iter().flatten().filter(|url| !url.is_empty()).collect()
    };
    let hub_server = create_box_hub(BoxHubDeps {
        gh_login: Some(Rc::new(move |context| {
            let gh_account = gh_account.clone();
            Box::pin(async move { box_gh_login(&context, &gh_account).await })
        })),
        builds: Some(builds.clone()),
        enabled: Some(Rc::new(move || on.get().is_some_and(|service| service.enabled()))),
        logger: Some(hub_logger),
        ..BoxHubDeps::new(deps.base_dir.clone(), Rc::new(ServiceRecords(built.clone())), verify_github_oidc(), Rc::new(daemon_urls))
    });
    let hub: Rc<dyn BoxHub> = hub_server.clone();

    let config_sync = BoxConfigSyncService::new(BoxConfigSyncOptions {
        publish: Some(box_config_changes_publisher(deps.broadcaster.clone())),
        logger: Some(line_logger.clone()),
        ..BoxConfigSyncOptions::new(deps.base_dir.clone(), hub.clone())
    });
    // Agent config stays in sync for a box's whole life (spec §8.3): every scope a live project box was synced with, at setup or at a chat's launch, stays
    // watched until its destroy or the plugin's switch-off.
    let live = built.clone();
    let watches = BoxConfigWatches::new(BoxConfigWatchesOptions {
        sync: config_sync.clone(),
        active: Rc::new(move |box_id| {
            let Some(service) = live.get().filter(|service| service.enabled()) else { return false };
            service.registry.get(box_id).is_some_and(|record| record.purpose == "project" && is_live_state(&record.state))
        }),
        logger: Some(line_logger),
    });
    let watched_sync = watches.syncing(config_sync.clone());

    // Plugin tooling in boxes (spec §10): Better TS Typecheck's engine for the box's target.
    let status_changed = Rc::downgrade(&deps.plugins);
    let tooling = create_box_tooling_provisioner(BoxToolingProvisionerDeps {
        registry: Some(Rc::new(ServiceRegistry(built.clone()))),
        logger: Some(deps.logger.clone()),
        on_status_change: Some(Rc::new(move |_| {
            if let Some(plugins) = status_changed.upgrade() {
                plugins.box_tooling_changed();
            }
        })),
        ..BoxToolingProvisionerDeps::new(
            deps.base_dir.clone(),
            hub.clone(),
            vec![create_ts_rust_tooling_plugin(TsRustToolingPluginOptions { source: deps.plugins.clone(), registry: None, fetch: None })],
            deps.workspaces_dir.clone(),
        )
    });
    let statuses = Rc::downgrade(&tooling);
    let status_source = move |plugin_id: PluginId| statuses.upgrade().map(|tooling| tooling.plugin_statuses(plugin_id.as_str())).unwrap_or_default();
    deps.plugins.set_box_tooling_status_source(Some(Rc::new(status_source)));

    // A daemon reachable at a fixed public origin may say so; otherwise the plugin's Connection settings name the URL boxes dial.
    let public_url = deps.env.get("ORQUESTER_PUBLIC_URL").map(|url| str16::trim(url).to_owned()).filter(|url| !url.is_empty());
    let local_tailscale = deps.local_tailscale.clone().unwrap_or_else(|| create_local_tailscale(LocalTailscaleDeps::new(deps.daemon_http.clone())));
    let current = builds.clone();
    let service = create_daemon_box_service(
        DaemonBoxHost {
            base_dir: deps.base_dir.clone(),
            keys_dir: deps.keys_dir.clone(),
            home: deps.home.clone(),
            accounts_file: deps.accounts_file.clone(),
            accounts: deps.accounts.clone(),
            agent_accounts: deps.agent_accounts.clone(),
            plugins: deps.plugins.clone(),
            broadcaster: deps.broadcaster.clone(),
            public_origin: Rc::new(move || public_url.clone()),
            logger: Some(deps.logger.clone()),
        },
        DaemonBoxParts {
            providers: box_providers(),
            hub: hub.clone(),
            build_bootstrap: Rc::new(build_bootstrap),
            tailscale: Rc::new(|credentials| -> Rc<dyn TailscaleKeys> {
                create_tailscale_keys(TailscaleKeysDeps::new(Rc::new(move || tailscale_api_credentials(&credentials))))
            }),
            config_sync: Some(watched_sync.clone()),
            tooling: Some(tooling.clone()),
            blacksmith: Some(create_blacksmith_setup_driver(BlacksmithSetupDriverOptions::default())),
            agent_builds: Some(Rc::new(move || {
                let current = current.clone();
                Box::pin(async move { current.current().await })
            })),
            local_tailscale: Some(local_tailscale),
            daemon_http: Some(deps.daemon_http.clone()),
        },
    );
    _ = built.0.set(Rc::downgrade(&service));
    let registry: Rc<dyn BoxRegistry> = service.registry.clone();

    let terminals = BoxTerminalManager::new(BoxTerminalDeps {
        tooling: Some(tooling.clone()),
        // Terminals closed while their box was away are ended when it is back, across restarts too.
        pending_kills_file: Some(box_pending_terminal_kills_path(&deps.base_dir)),
        logger: Some(log.warn_with_meta()),
        ..BoxTerminalDeps::new(registry.clone(), hub.clone())
    });
    let git_route = create_box_git_route_resolver(registry.clone());
    // Desktops of Linux box projects run in their VM; the GUI installer sets up the desktop stack there.
    let desktops = BoxDesktops::new(BoxDesktopsDeps {
        tooling: Some(tooling.clone()),
        voxl: deps.voxl_status.clone(),
        ..BoxDesktopsDeps::new(registry.clone(), hub.clone(), gui.clone())
    });
    // A box project's chat forwards temporary-box ports into its own box (the hub's `host-tcp` channels).
    let project_forwards = ProjectBoxForwards::new(ProjectBoxForwardsDeps { hub: hub.clone(), registry: registry.clone(), logger: Some(log.warn_with_meta()) });

    // Agent SSH (spec 2026-11-22 §4.3): built after `project_forwards`, so a project box's re-listen on connect is queued before the aliases' checks of
    // their forwards. Chats are known from `attach` on.
    let chats = Chats::default();
    let include_setting = deps.ssh_config_include.clone().unwrap_or_else(|| Rc::new(|| Box::pin(async { Ok(false) })));
    let agent_ssh = AgentSsh::new(AgentSshDeps {
        project_forwards: Some(project_forwards.clone()),
        logger: Some(Rc::new(log.clone())),
        ..AgentSshDeps::new(deps.base_dir.clone(), deps.home.clone(), hub.clone(), registry.clone(), Rc::new(chats.clone()), include_setting)
    });
    let removing = agent_ssh.clone();
    service.byo.set_before_remove(Rc::new(move |box_id| {
        let removing = removing.clone();
        Box::pin(async move {
            removing.machine_removing(&box_id).await;
            Ok(())
        })
    }));

    let workflow_sandbox = BoxSandboxDeps { tooling: Some(tooling.clone()), ..BoxSandboxDeps::new(registry.clone(), hub) };
    Rc::new_cyclic(|this| DaemonBoxes {
        temporary_boxes: Rc::new(ServiceTemporaryBoxes(service.clone())),
        service,
        registry,
        hub: hub_server,
        tooling,
        config_sync,
        builds,
        desktops,
        project_forwards,
        git_route,
        workflow_sandbox,
        machine_ssh_access: create_machine_ssh_access(agent_ssh.clone()),
        agent_ssh,
        this: this.clone(),
        deps,
        log,
        gui,
        gh_api,
        watches,
        watched_sync,
        terminals,
        transcripts: RefCell::default(),
        broker: RefCell::default(),
        lends: RefCell::default(),
        forwards: RefCell::default(),
        box_browsers: RefCell::default(),
        chats,
        agent_profile: RefCell::default(),
        temporary_box_tools: RefCell::default(),
        disconnect_tools: RefCell::default(),
        unsubscribers: RefCell::default(),
        forgotten: RefCell::default(),
        templates_starting: RefCell::default(),
    })
}

#[cfg(test)]
#[path = "wiring_test.rs"]
mod wiring_test;
