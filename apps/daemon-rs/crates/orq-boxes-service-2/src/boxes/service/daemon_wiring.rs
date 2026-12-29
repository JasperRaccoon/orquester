//! Port of apps/daemon/src/boxes/service/daemon-wiring.ts
//!
//! The box service over the daemon's own services: Git hosting accounts ([`AccountsService`]), the managed agent account homes, the plugin switch
//! ([`PluginsService`]) and the `/events` broadcaster. `start_daemon` calls [`create_daemon_box_service`] with the other modules' parts (hub, adapters,
//! bootstrap, Tailscale, sync, tooling, the Blacksmith driver).
use super::known_hosts::{KnownHostsForBoxOptions, known_hosts_for_box};
use super::{BoxService, BoxServiceDeps, create_box_service};
use async_trait::async_trait;
use orq_api_5::api_pkg::{AccountSummary, AgentAdapterId, PluginId};
use orq_agent_host_orchestration_1::agent_host::boxes::box_tools::{EnsureBoxAgentCliInput, box_login_path, ensure_box_agent_cli};
use orq_boxes_1::boxes::contracts::{
    BoxAgentId, BoxConfigSync, BoxConnection, BoxHub, BoxProviderRegistry, BoxToolingProvisioner, BuildBootstrap, TailscaleKeys,
};
use orq_boxes_remote_2::boxes::remote::git_auth::BoxGitEndpoint;
use orq_boxes_service_1::boxes::service::git_setup::BoxGitIdentity;
use orq_boxes_service_1::boxes::service::lifecycle::{BoxAgentCliEnsured, BoxAgentClis, BoxGitAccess, CurrentAgentBuild, ManagedAgentHome};
use orq_boxes_service_1::boxes::service::settings::{BlacksmithSetupDriver, BoxHostingAccounts, CreateBoxRepoOptions, ResolvedBoxClone, TailscaleCredentials};
use orq_boxes_service_1::boxes::tailscale::local::{DaemonHttpAddress, LocalTailscale};
use orq_config_3::config_pkg::parse_accounts_config;
use orq_html_preview_1::plugins::plugins_service::PluginsService;
use orq_root_3::broadcaster::EventPublisher;
use orq_root_4::agent_accounts::AgentAccountsService;
use orq_providers_1::providers::types::CreateRepoOpts;
use orq_root_6::accounts::{AccountsService, CreatedRepo};
use rt::console::Logger;
use rt::{Result, json};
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
    let accounts = agent_accounts.list().accounts;
    let in_boxes = accounts.into_iter().filter_map(|account| {
        let agent = *BOX_AGENTS.iter().find(|agent| agent.as_str() == account.agent.as_str())?;
        Some(ManagedAgentHome { agent, home: agent_accounts.home_path(agent.as_str(), &account.id), account_id: account.id })
    });
    in_boxes.collect()
}

struct HostingAccounts(Rc<AccountsService>);
#[async_trait(?Send)]
impl BoxHostingAccounts for HostingAccounts {
    async fn list(&self) -> Result<Vec<AccountSummary>> {
        self.0.list().await
    }
    async fn token(&self, account_id: &str) -> Result<Option<String>> {
        self.0.hosting_token(account_id).await
    }
    async fn resolve_clone(&self, account_id: &str, input: &str) -> Result<ResolvedBoxClone> {
        let target = self.0.resolve_clone_target(account_id, input).await?;
        Ok(ResolvedBoxClone { url: target.url, name: target.name })
    }
    async fn create_repo(&self, account_id: &str, options: CreateBoxRepoOptions) -> Result<String> {
        let CreateBoxRepoOptions { owner, name, visibility, description } = options;
        let created = self.0.create_repo(account_id, &CreateRepoOpts { owner, name, visibility, description }).await?;
        self.0.clone_url_for_repo(account_id, &CreatedRepo::from(&created)).await
    }
}

struct HostGit {
    accounts: Rc<AccountsService>,
    accounts_file: String,
    keys_dir: String,
    home: String,
}
#[async_trait(?Send)]
impl BoxGitAccess for HostGit {
    async fn identity(&self, account_id: &str) -> Result<Option<BoxGitIdentity>> {
        let account = self.accounts.list().await?.into_iter().find(|candidate| candidate.id == account_id);
        Ok(account.and_then(|account| {
            let name = Some(account.git_name).filter(|name| !name.is_empty())?;
            let email = Some(account.git_email).filter(|email| !email.is_empty())?;
            Some(BoxGitIdentity { name, email })
        }))
    }
    /// Read per call from accounts.json (public fields only; the token stays where it is).
    async fn endpoint(&self, account_id: &str) -> Result<Option<BoxGitEndpoint>> {
        let Ok(text) = rt::fs::read_file_to_string(&self.accounts_file).await else { return Ok(None) };
        let Ok(config) = json::parse(&text).and_then(|config| parse_accounts_config(&config)) else { return Ok(None) };
        Ok(config.accounts.into_iter().find(|candidate| candidate.id == account_id).map(BoxGitEndpoint::from))
    }
    async fn known_hosts(&self, host: &str, port: Option<u16>) -> Result<String> {
        Ok(known_hosts_for_box(KnownHostsForBoxOptions { keys_dir: self.keys_dir.clone(), home: self.home.clone(), host: host.into(), port }).await)
    }
}

struct AgentClis;
#[async_trait(?Send)]
impl BoxAgentClis for AgentClis {
    async fn ensure(&self, connection: Rc<dyn BoxConnection>, agent: BoxAgentId, on_progress: Rc<dyn for<'l> Fn(&'l str)>) -> Result<BoxAgentCliEnsured> {
        // A fresh PATH probe: the toolchain step may just have put Node.js on it.
        let input = EnsureBoxAgentCliInput { path: box_login_path(&connection, true).await?, on_progress: Some(on_progress), ..Default::default() };
        let adapter = match agent {
            BoxAgentId::Claude => AgentAdapterId::Claude,
            BoxAgentId::Codex => AgentAdapterId::Codex,
            BoxAgentId::Grok => AgentAdapterId::Grok,
        };
        let cli = ensure_box_agent_cli(&connection, adapter, input).await?;
        Ok(BoxAgentCliEnsured { installed: cli.installed })
    }
}

/// The service over the daemon's own services.
pub fn create_daemon_box_service(host: DaemonBoxHost, parts: DaemonBoxParts) -> Rc<BoxService> {
    let DaemonBoxHost { base_dir, keys_dir, home, accounts_file, accounts, agent_accounts, plugins, broadcaster, public_origin, logger } = host;
    let DaemonBoxParts { providers, hub, build_bootstrap, tailscale, config_sync, tooling, blacksmith, agent_builds, local_tailscale, daemon_http } = parts;
    let switch = plugins.clone();
    create_box_service(BoxServiceDeps {
        base_dir,
        providers,
        hub,
        build_bootstrap,
        tailscale,
        config_sync,
        tooling,
        accounts: Rc::new(HostingAccounts(accounts.clone())),
        git: Rc::new(HostGit { accounts, accounts_file, keys_dir, home }),
        managed_agent_homes: Rc::new(move || managed_agent_homes(&agent_accounts)),
        agent_clis: Some(Rc::new(AgentClis)),
        blacksmith,
        agent_builds,
        plugin_enabled: Rc::new(move || {
            let plugins = switch.clone();
            Box::pin(async move { Ok(plugins.get(PluginId::EphemeralVms).await?.enabled) })
        }),
        on_plugin_change: Rc::new(move |listener| {
            plugins.events.on(move |response| {
                listener(response.plugins.iter().any(|plugin| plugin.id == PluginId::EphemeralVms && plugin.enabled));
            })
        }),
        publish: Rc::new(move |channel, event, payload| broadcaster.publish(channel, event, payload)),
        public_origin,
        local_tailscale,
        daemon_http,
        clock: None,
        logger,
    })
}
