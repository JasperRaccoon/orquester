//! Port of apps/daemon/src/boxes/service/daemon-wiring.ts
//!
//! The box service over the daemon's own services: Git hosting accounts ([`AccountsService`]), the managed agent account homes, the plugin switch
//! ([`PluginsService`]) and the `/events` broadcaster. `start_daemon` calls [`create_daemon_box_service`] with the other modules' parts (hub, adapters,
//! bootstrap, Tailscale, sync, tooling, the Blacksmith driver).
use super::BoxService;
use orq_boxes_1::boxes::contracts::{
    BoxAgentId, BoxConfigSync, BoxHub, BoxProviderRegistry, BoxToolingProvisioner, BuildBootstrap, TailscaleKeys,
};
use orq_boxes_service_1::boxes::service::lifecycle::{CurrentAgentBuild, ManagedAgentHome};
use orq_boxes_service_1::boxes::service::settings::{BlacksmithSetupDriver, TailscaleCredentials};
use orq_boxes_service_1::boxes::tailscale::local::{DaemonHttpAddress, LocalTailscale};
use orq_html_preview_1::plugins::plugins_service::PluginsService;
use orq_root_3::broadcaster::EventPublisher;
use orq_root_4::agent_accounts::AgentAccountsService;
use orq_root_6::accounts::AccountsService;
use rt::console::Logger;
use std::rc::Rc;

const BOX_AGENTS: &[BoxAgentId] = &[BoxAgentId::Claude, BoxAgentId::Codex, BoxAgentId::Grok];

/// The daemon's own services.
#[derive(Clone)]
pub struct DaemonBoxHost {
    pub base_dir: String,
    /// `<appdir>/daemon/keys` (the daemon-owned known_hosts lives there).
    pub keys_dir: String,
    /// The daemon user's home (its `~/.ssh/known_hosts`).
    pub home: String,
    /// `accounts.json`: an account's git endpoint (provider, hosts) for the box's SSH-only git setup.
    pub accounts_file: String,
    pub accounts: Rc<AccountsService>,
    pub agent_accounts: Rc<AgentAccountsService>,
    pub plugins: Rc<PluginsService>,
    pub broadcaster: Rc<dyn EventPublisher>,
    /// The daemon's configured public origin, when it has one.
    pub public_origin: Rc<dyn Fn() -> Option<String>>,
    pub logger: Option<Rc<dyn Logger>>,
}

/// The parts other box modules provide (the same fields of [`super::BoxServiceDeps`]).
#[derive(Clone)]
pub struct DaemonBoxParts {
    pub providers: BoxProviderRegistry,
    pub hub: Rc<dyn BoxHub>,
    pub build_bootstrap: BuildBootstrap,
    pub tailscale: Rc<dyn Fn(TailscaleCredentials) -> Rc<dyn TailscaleKeys>>,
    pub config_sync: Option<Rc<dyn BoxConfigSync>>,
    pub tooling: Option<Rc<dyn BoxToolingProvisioner>>,
    pub blacksmith: Option<Rc<dyn BlacksmithSetupDriver>>,
    pub agent_builds: Option<CurrentAgentBuild>,
    pub local_tailscale: Option<Rc<dyn LocalTailscale>>,
    pub daemon_http: Option<Rc<dyn Fn() -> DaemonHttpAddress>>,
}

/// Every managed account home of an agent that runs in boxes (the setup's `config` step syncs each).
pub fn managed_agent_homes(agent_accounts: &AgentAccountsService) -> Vec<ManagedAgentHome> {
    todo!()
}

/// The service over the daemon's own services.
pub fn create_daemon_box_service(host: DaemonBoxHost, parts: DaemonBoxParts) -> Rc<BoxService> {
    todo!()
}
