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
use super::agent_ssh::{AgentSsh, AgentSshAliasInfo};
use super::tooling::provisioner::BoxToolingProvisionerHandle;
use fastify::Fastify;
use orq_agent_chat_3::agent_chat::session_router::ChatAwareSessionManager;
use orq_agent_chat_5::agent_chat::service::AgentChatService;
use orq_agent_profile_2::agent_profile::service::AgentProfileService;
use orq_api_5::api_pkg::DesktopVoxlStatus;
use orq_boxes_1::boxes::contracts::BoxRegistry;
use orq_boxes_remote_2::boxes::remote::exec::sandbox::BoxSandboxDeps;
use orq_boxes_service_1::boxes::tailscale::local::{DaemonHttpAddress, LocalTailscale};
use orq_boxes_service_2::boxes::hub::{BoxAgentBuilds, BoxHubServer};
use orq_boxes_service_2::boxes::remote::desktop::BoxDesktops;
use orq_boxes_service_2::boxes::remote::gui::BoxGuiInstaller;
use orq_boxes_service_2::boxes::service::BoxService;
use orq_boxes_service_2::machines::ports::MachineSshAccessPort;
use orq_boxes_sync_1::boxes::sync::BoxConfigSyncService;
use orq_boxes_temporary_1::boxes::temporary::project_forwards::ProjectBoxForwards;
use orq_boxes_temporary_1::boxes::temporary::tools::TemporaryBoxTools;
use orq_html_preview_1::plugins::plugins_service::PluginsService;
use orq_root_2::browsers::BrowserManager;
use orq_root_3::broadcaster::EventPublisher;
use orq_root_3::git::GitRouteResolver;
use orq_root_4::agent_accounts::AgentAccountsService;
use orq_root_6::accounts::AccountsService;
use orq_root_6::registry::RegistryService;
use orq_root_6::sessions::{ISessionManager, SessionIndexContributor};
use rt::console::Logger;
use rt::{Env, LocalBoxFuture, Result};
use serde_json::Value;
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
}
impl DaemonBoxes {
    /// Wrap the host session manager so box projects' terminals run in their box.
    pub fn wrap_sessions(
        &self,
        create_host: impl FnOnce(Rc<dyn SessionIndexContributor>) -> Rc<dyn ISessionManager>,
        chat_index: Rc<dyn SessionIndexContributor>,
    ) -> Rc<dyn ISessionManager> {
        todo!()
    }
    /// A machine-level alias of a paired machine's box as agents type it, for `list_machines`; `None` when it has none.
    pub fn machine_ssh_alias(&self, box_id: &str) -> Option<AgentSshAliasInfo> {
        self.agent_ssh.machine_alias(box_id)
    }
    /// Load the records and follow the plugin switch. Before `ISessionManager::reattach`.
    pub async fn start(&self) {
        todo!()
    }
    /// The token broker, lends, forwards, bridges, agent SSH and the temporary-box tools, over the services that exist now.
    pub async fn attach(&self, attachment: DaemonBoxesAttachment) -> Result<()> {
        todo!()
    }
    /// The Browser tab's URL suggestions: box projects get their box's listening ports.
    pub async fn browser_suggestions(&self, project_path: &str, sniffed: Vec<String>) -> Vec<String> {
        todo!()
    }
    /// Tailnet previews (tailnet machines spec §4.7.4): the host loopback port forwarding to `port` of a box project's box (the dev-server forward,
    /// made on first use); `None` for a host project.
    pub async fn preview_host_port(&self, project_path: &str, port: u16) -> Result<Option<u16>> {
        todo!()
    }
    /// The daemon's workspaces root moved.
    pub fn workspaces_changed(&self) {
        self.tooling.workspaces_changed();
    }
    /// One transport's box routes. The service's own are registered by `create_server` (`BoxService::register_routes`).
    pub fn register_routes(&self, app: &Fastify, mode: DaemonBoxesRouteMode) {
        todo!()
    }
    /// Shutdown. A part that does not stop is logged.
    pub async fn stop(&self) {
        todo!()
    }
}

rt::string_enum! {
    /// The transport [`DaemonBoxes::register_routes`] is called for.
    pub enum DaemonBoxesRouteMode { Local = "local", Remote = "remote" }
}

/// Build every box module over the daemon's services; nothing runs before [`DaemonBoxes::start`].
pub fn create_daemon_boxes(deps: DaemonBoxesDeps) -> Rc<DaemonBoxes> {
    todo!()
}
