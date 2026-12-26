//! Port of apps/daemon/src/agent-profile/adapters/codex/index.ts
//!
//! Agent profile: the Codex adapter (spec §3 Codex column, §4.6 Codex).
//!
//! Where each kind lives and how it is written:
//!
//! | kind | read from | written through |
//! |---|---|---|
//! | instructions | `<CODEX_HOME>/AGENTS.md` (+ warning when a non-empty `AGENTS.override.md` shadows it) | `write_profile_file` |
//! | mcp | `config/read` user layer `mcp_servers` | `config/batchWrite` (`expectedVersion`, `reloadUserConfig`); off = `enabled = false`, on = the key deleted |
//! | skill | `skills/list` merged with a scan of `<CODEX_HOME>/skills` and `~/.agents/skills` | `write_skill` / `remove_profile_path`; off/on = `skills/config/write` |
//! | plugin | `plugin/installed` + the user layer's `[plugins."<id>"]` | `plugin/install`, `plugin/uninstall`; off/on = `config/batchWrite plugins."<id>".enabled` |
//! | marketplace | the user layer's `[marketplaces.<name>]` | `marketplace/add`, `marketplace/remove` |
//! | hook | `<CODEX_HOME>/hooks.json` + `hooks.state` + `hooks/list` | `write_profile_file_verified` for `hooks.json`, then ONE `config/batchWrite` of `hooks.state` (re-keyed, `hooks.rs`) |
//! | command | legacy `<CODEX_HOME>/prompts/*.md` | read-only; delete = `remove_profile_path` |
//!
//! `config.toml` is never written by this module directly: every change goes
//! through the app-server's config API, which keeps comments, checks the user
//! layer's version (a mismatch is our 409), validates the whole config, and
//! writes through a symlinked `config.toml` to its target (verified on
//! 0.155.1). The app-server is `codex_config_client.rs`.
//!
//! Decisions worth knowing:
//! - Skills: bundled `.system` skills (`source: bundled`) and plugin skills
//!   (`source: plugin`) are toggled BY NAME through `skills/config/write`,
//!   which Codex supports natively and which affects Codex only; they are
//!   neither editable nor deletable here. `~/.agents/skills` skills are
//!   `inherited` ("Shared · ~/.agents") and toggled by path, for Codex only.
//! - Plugins: installs materialize into `<CODEX_HOME>/plugins/cache`, but every
//!   managed account home keeps its OWN `plugins/` cache while `config.toml`
//!   is shared, so a plugin installed here is enabled for every account yet
//!   materialized only in the system home. A plugin whose cache is missing in
//!   the system home carries a `plugin-cache-missing` warning.
//! - Plugin-provided MCP servers, skills and hooks are listed read-only with a
//!   plugin badge (plugin skills are toggleable, above).
//! - Hooks: one item per handler. Orquester's own groups (`agent-hook.sh`) are
//!   locked. A new or edited hook is written trusted (`trusted_hash`) and keeps
//!   (or gets) `enabled` for every path `hooks.json` is seen from: the system
//!   path and each managed account home whose `hooks.json` resolves to the same
//!   file. New groups go before Orquester's managed group, which stays last as
//!   `agent_hooks.rs` lays it out.
//! - Commands: Codex no longer loads custom prompts, so they are listed off,
//!   with a warning, and can only be deleted (or copied to another agent).
pub mod codex_config_client;
pub mod hooks;
pub mod mcp;

use async_trait::async_trait;
use codex_config_client::{CodexConfigClient, CodexConfigClientFactory, CodexPluginSummary};
use orq_agent_profile_infra_1::agent_profile::adapters::types::{
    AdapterFuture, AdapterMutationResult, AdapterSnapshot, KeepBothRequest, KeepBothTaken, PluginSourceLocation, PortableItem, ProfileAdapter,
    ProfileAdapterContext,
};
use orq_agent_profile_infra_2::agent_profile::infra::{ProfileBackups, SecretDigester};
use orq_api_5::api_pkg::{
    AgentProfileAgentId, MarketplacePluginEntry, ProfileConflictPolicy, ProfileInstructionsResponse, ProfileItemDetail, ProfileItemDraft,
};
use rt::Result;
use std::cell::RefCell;
use std::rc::Rc;

const AGENT: AgentProfileAgentId = AgentProfileAgentId::Codex;
const LABEL: &str = "Codex";

/// What the adapter is built with, next to its context.
#[derive(Clone)]
pub struct CodexProfileAdapterDeps {
    pub backups: Rc<ProfileBackups>,
    /// Default [`codex_config_client::create_codex_app_server_client`].
    pub config_client: Option<CodexConfigClientFactory>,
    /// The CLI's binary as the registry resolves it NOW, asked where TS reads `this.ctx.bin`. In TS the context's `bin` is a getter, so
    /// a CLI installed or moved after boot is picked up; the Rust context holds a value, so the daemon's factory passes the getter here.
    /// Default: the context's `bin`.
    pub bin: Option<Rc<dyn Fn() -> Option<String>>>,
}
impl CodexProfileAdapterDeps {
    /// `{ backups }`.
    pub fn new(backups: Rc<ProfileBackups>) -> Self {
        Self { backups, config_client: None, bin: None }
    }
}

/// The Codex [`ProfileAdapter`].
pub struct CodexProfileAdapter {
    ctx: ProfileAdapterContext,
    deps: CodexProfileAdapterDeps,
    /// Keyed digests of MCP secret values for revisions (never the values themselves).
    secrets: SecretDigester,
    client: RefCell<Option<Rc<dyn CodexConfigClient>>>,
    /// The `codex` binary `client` was made for.
    client_bin: RefCell<Option<String>>,
}

impl CodexProfileAdapter {
    /// `new CodexProfileAdapter(ctx, deps)`: starts no app-server yet.
    pub fn new(ctx: ProfileAdapterContext, deps: CodexProfileAdapterDeps) -> Rc<Self> {
        Rc::new(Self { ctx, deps, secrets: SecretDigester::new(), client: RefCell::default(), client_bin: RefCell::default() })
    }
}

#[async_trait(?Send)]
impl ProfileAdapter for CodexProfileAdapter {
    fn agent(&self) -> AgentProfileAgentId {
        AGENT
    }

    async fn snapshot(&self) -> Result<AdapterSnapshot> {
        todo!()
    }

    async fn read_item(&self, id: &str) -> Result<ProfileItemDetail> {
        todo!()
    }

    async fn create(&self, draft: ProfileItemDraft, on_conflict: ProfileConflictPolicy) -> Result<AdapterMutationResult> {
        todo!()
    }

    async fn update(&self, id: &str, revision: &str, draft: ProfileItemDraft) -> Result<AdapterMutationResult> {
        todo!()
    }

    async fn set_enabled(&self, id: &str, revision: &str, enabled: bool) -> Result<AdapterMutationResult> {
        todo!()
    }

    async fn remove(&self, id: &str, revision: &str) -> Result<AdapterMutationResult> {
        todo!()
    }

    fn trust<'a>(&'a self, id: &'a str, revision: &'a str) -> Option<AdapterFuture<'a, AdapterMutationResult>> {
        Some(Box::pin(async move { todo!() }))
    }

    async fn read_instructions(&self) -> Result<ProfileInstructionsResponse> {
        todo!()
    }

    async fn write_instructions(&self, text: &str, revision: &str) -> Result<AdapterMutationResult> {
        todo!()
    }

    fn list_marketplace_plugins<'a>(&'a self, marketplace: &'a str) -> Option<AdapterFuture<'a, Vec<MarketplacePluginEntry>>> {
        Some(Box::pin(async move { todo!() }))
    }

    /// `plugin/list`: a local plugin's directory (its `source.path`) inside the marketplace's checkout, else what Codex fetches.
    fn plugin_source<'a>(&'a self, marketplace: &'a str, plugin: &'a str) -> Option<AdapterFuture<'a, PluginSourceLocation>> {
        Some(Box::pin(async move { todo!() }))
    }

    fn keep_both_names<'a>(
        &'a self,
        requests: &'a [KeepBothRequest],
        also_taken: Option<&'a KeepBothTaken>,
    ) -> Option<AdapterFuture<'a, Vec<String>>> {
        Some(Box::pin(async move { todo!() }))
    }

    async fn export_item(&self, id: &str) -> Result<PortableItem> {
        todo!()
    }

    async fn import_item(&self, item: PortableItem, on_conflict: ProfileConflictPolicy) -> Result<AdapterMutationResult> {
        todo!()
    }

    fn watch_paths(&self) -> Vec<String> {
        todo!()
    }

    async fn close(&self) -> Result<()> {
        todo!()
    }
}

/// Where a Codex marketplace plugin lives before it is installed. `plugin/list` names a marketplace by its MANIFEST
/// (`<root>/.agents/plugins/marketplace.json`, Codex 0.155; or a Claude-layout `<root>/.claude-plugin/marketplace.json`): the checkout
/// whose commit a card pins is `<root>`, and a relative `source.path` is relative to it (an absolute one, as Codex reports a local
/// source, is taken as it is). Whether the directory really lies inside the checkout is decided on realpaths by the service
/// (`plugin_preview`): one outside is shown, its commit unpinned. A source with no path is one Codex fetches at install. Reads only
/// `version`, `local_version` and `source` of the summary.
pub fn codex_plugin_location(manifest_path: Option<&str>, summary: &CodexPluginSummary) -> PluginSourceLocation {
    todo!()
}

/// The checkout a marketplace manifest belongs to: `<root>/.agents/plugins/marketplace.json` → `<root>`;
/// `<root>/.claude-plugin/marketplace.json` → `<root>`; another `.json` file → its directory; a directory → itself.
pub fn codex_marketplace_root(manifest_path: &str) -> String {
    todo!()
}
