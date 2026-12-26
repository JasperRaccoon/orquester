//! Port of apps/daemon/src/secrets/wiring.ts
//!
//! Secrets management in the running daemon: the store (`service.rs`), the run engine (`runs.rs`), the owner's routes (`routes.rs`) and the run port
//! behind `DaemonApi`'s `secret_run_*` (the catalog tools).
//!
//! The plugin switch (`SECRET_FILES_PLUGIN_ID`, shared with the secret-file vaults) is followed live: while it is off every change is refused, no run
//! starts (the port is `None`: the tools answer SECRETS_UNAVAILABLE), and the running runs are stopped. Machines are the owner's paired machines an
//! agent may use for commands: visible to agents, Commands on, paired and connected now.
use super::runs::SecretRuns;
use super::service::{SecretsLogger, SecretsService};
use fastify::Fastify;
use orq_boxes_1::boxes::contracts::BoxHub;
use orq_contracts_1::mcp::daemon_api_contract::SecretRunsToolPort;
use orq_html_preview_1::plugins::plugins_service::PluginsService;
use orq_machines_1::machines::registry::MachineRegistry;
use orq_root_3::broadcaster::EventPublisher;
use orq_root_3::git::GitOriginReader;
use rt::events::Subscription;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// The machines registry and the box links.
#[derive(Clone)]
pub struct DaemonSecretsMachines {
    pub registry: Rc<MachineRegistry>,
    pub hub: Rc<dyn BoxHub>,
}

/// The argument of [`create_daemon_secrets`].
#[derive(Clone)]
pub struct DaemonSecretsDeps {
    /// `secrets_store_path(base_dir)`.
    pub file: String,
    pub workspaces_dir: Rc<dyn Fn() -> String>,
    pub fs_root: Rc<dyn Fn() -> String>,
    pub git: Rc<dyn GitOriginReader>,
    pub plugins: Rc<PluginsService>,
    pub broadcaster: Rc<dyn EventPublisher>,
    /// Read per call: both exist before any run. Also called by [`create_daemon_secrets`] itself, to follow the links: `None` then means they are never
    /// followed.
    pub machines: Rc<dyn Fn() -> Option<DaemonSecretsMachines>>,
    /// The plugin was turned on or off after `start`: the run tools' advertisement follows.
    pub tools_changed: Option<Rc<dyn Fn()>>,
    /// Default `console`.
    pub logger: Option<Rc<dyn SecretsLogger>>,
}

/// The secrets feature. Shared as `Rc<DaemonSecrets>`.
pub struct DaemonSecrets {
    pub service: Rc<SecretsService>,
    pub runs: Rc<SecretRuns>,
    deps: DaemonSecretsDeps,
    logger: Rc<dyn SecretsLogger>,
    /// The plugin's switch, shared with the service's `enabled`.
    enabled: Rc<Cell<bool>>,
    port: Rc<dyn SecretRunsToolPort>,
    plugins_subscription: RefCell<Option<Subscription>>,
}
impl DaemonSecrets {
    /// The run port behind `DaemonApi`'s `secret_run_*`; `None` while the plugin is off.
    pub fn tool_port(&self) -> Option<Rc<dyn SecretRunsToolPort>> {
        self.enabled.get().then(|| self.port.clone())
    }
    /// Load the store and start following the plugin switch.
    pub async fn start(&self) {
        todo!()
    }
    /// One transport's secrets routes.
    pub fn register_routes(&self, app: &Fastify) {
        todo!()
    }
    /// A chat closed: its running runs stop.
    pub fn chat_closed(&self, thread_id: &str) {
        self.runs.chat_closed(thread_id);
    }
    /// Stop following the plugin switch, stop every run and wait for the store's writes.
    pub async fn stop(&self) {
        todo!()
    }
}

/// Build the store, the run engine and the run port; nothing is read before [`DaemonSecrets::start`].
pub fn create_daemon_secrets(deps: DaemonSecretsDeps) -> Rc<DaemonSecrets> {
    todo!()
}
