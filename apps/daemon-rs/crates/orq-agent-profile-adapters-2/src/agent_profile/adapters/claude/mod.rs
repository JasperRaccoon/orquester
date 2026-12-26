//! Port of apps/daemon/src/agent-profile/adapters/claude/index.ts
//!
//! Claude Code (2.1.280) adapter: ALL of Claude's global configuration format knowledge (spec §3, §4.6).
//!
//! | Kind | Where | Off |
//! |---|---|---|
//! | instructions | `<claude_dir>/CLAUDE.md` | none |
//! | mcp | `~/.claude.json` `mcpServers` (under Claude's lock, `claude_json`) | `deniedMcpServers: [{serverName}]` in settings.json; also blocks a project server of that name |
//! | skill | `<claude_dir>/skills/<name>/SKILL.md` (`synced/` is CLI-owned and not listed) | `skillOverrides.<name> = "off"`; on deletes the key |
//! | plugin | `plugins/installed_plugins.json` (user scope); `claude plugin install/uninstall --scope user` | `enabledPlugins[id] = false` |
//! | marketplace | `plugins/known_marketplaces.json` + settings `extraKnownMarketplaces`; `claude plugin marketplace add/remove` | none |
//! | hook | settings.json `hooks` (one item per handler; Orquester's `agent-hook.sh` groups locked) | stash (Claude has no per-hook off) |
//! | command | `<claude_dir>/commands/**/*.md` (one folder level) | stash |
//!
//! Plugin-shipped skills, commands and MCP servers are listed as `plugin` items: on/off follows the plugin, nothing is editable here.
//! Plugin hooks are only counted (`provides`), not listed.
//!
//! Verified against the 2.1.280 binary: a missing `enabledPlugins` entry means the manifest's `defaultEnabled`, which defaults to ON;
//! `deniedMcpServers` merges from every settings source, the user file included; `skillOverrides` ignores plugin skills. The CLI runs with
//! HOME = the daemon user's home and no `CLAUDE_CONFIG_DIR` (unless the daemon's own moved `claude_dir`); installs never pass `-y`, so a
//! marketplace-declared install command is refused by the CLI instead of being run unseen. Turning a plugin or skill off keeps a value
//! "off" replaces (a version-constraint list, a `name-only` / `user-invocable-only` override) as a stash fragment for the next "on".
pub mod claude_json;
pub mod mcp;
pub mod plugins;
pub mod settings;

use async_trait::async_trait;
use orq_agent_profile_infra_1::agent_profile::adapters::types::{
    AdapterFuture, AdapterMutationResult, AdapterSnapshot, KeepBothRequest, KeepBothTaken, PluginSourceLocation, PortableItem, ProfileAdapter,
    ProfileAdapterContext,
};
use orq_agent_profile_infra_2::agent_profile::infra::{ProfileBackups, ProfileStash, RunAgentCliFn, SecretDigester, run_agent_cli_or_throw};
use orq_api_5::api_pkg::{
    AgentProfileAgentId, MarketplacePluginEntry, ProfileConflictPolicy, ProfileInstructionsResponse, ProfileItemDetail, ProfileItemDraft,
};
use std::rc::Rc;

const AGENT: &str = "claude";
/// The CLI-owned directory under `skills/` (and `plugins/`): never listed, never written.
const SYNCED_DIR: &str = "synced";
/// What `is_managed_group` looks for in a handler's command.
const MANAGED_HOOK_SCRIPT: &str = "agent-hook.sh";
const INSTALL_TIMEOUT_MS: i64 = 300_000;
const CLI_TIMEOUT_MS: i64 = 120_000;

/// What [`ClaudeProfileAdapter::new`] takes next to the context.
#[derive(Clone)]
pub struct ClaudeProfileAdapterDeps {
    pub backups: Rc<ProfileBackups>,
    pub stash: Rc<ProfileStash>,
    /// Default: [`run_agent_cli_or_throw`].
    pub run_cli: Option<RunAgentCliFn>,
    /// The CLI's binary as the registry resolves it NOW, asked before each CLI call. In TS the context's `bin` is a getter, so a CLI
    /// installed or moved after boot is picked up; the Rust context holds a value, so the daemon's factory passes the getter here.
    /// Default: the context's `bin`.
    pub bin: Option<Rc<dyn Fn() -> Option<String>>>,
}
impl ClaudeProfileAdapterDeps {
    /// `{ backups, stash }`.
    pub fn new(backups: Rc<ProfileBackups>, stash: Rc<ProfileStash>) -> Self {
        Self { backups, stash, run_cli: None, bin: None }
    }
}

/// Claude's adapter. Shared as `Rc<dyn ProfileAdapter>`; it keeps no state between calls: every call reads the disk.
pub struct ClaudeProfileAdapter {
    ctx: ProfileAdapterContext,
    backups: Rc<ProfileBackups>,
    stash: Rc<ProfileStash>,
    run_cli: RunAgentCliFn,
    bin: Rc<dyn Fn() -> Option<String>>,
    secrets: SecretDigester,
}

impl ClaudeProfileAdapter {
    pub fn new(ctx: ProfileAdapterContext, deps: ClaudeProfileAdapterDeps) -> Self {
        let fixed_bin = ctx.bin.clone();
        Self {
            ctx,
            backups: deps.backups,
            stash: deps.stash,
            run_cli: deps.run_cli.unwrap_or_else(|| Rc::new(|run| Box::pin(run_agent_cli_or_throw(run)))),
            bin: deps.bin.unwrap_or_else(|| Rc::new(move || fixed_bin.clone())),
            secrets: SecretDigester::new(),
        }
    }
}

#[async_trait(?Send)]
impl ProfileAdapter for ClaudeProfileAdapter {
    fn agent(&self) -> AgentProfileAgentId {
        AgentProfileAgentId::Claude
    }

    async fn snapshot(&self) -> rt::Result<AdapterSnapshot> {
        todo!()
    }

    async fn read_item(&self, id: &str) -> rt::Result<ProfileItemDetail> {
        todo!()
    }

    async fn create(&self, draft: ProfileItemDraft, on_conflict: ProfileConflictPolicy) -> rt::Result<AdapterMutationResult> {
        todo!()
    }

    async fn update(&self, id: &str, revision: &str, draft: ProfileItemDraft) -> rt::Result<AdapterMutationResult> {
        todo!()
    }

    async fn set_enabled(&self, id: &str, revision: &str, enabled: bool) -> rt::Result<AdapterMutationResult> {
        todo!()
    }

    async fn remove(&self, id: &str, revision: &str) -> rt::Result<AdapterMutationResult> {
        todo!()
    }

    async fn read_instructions(&self) -> rt::Result<ProfileInstructionsResponse> {
        todo!()
    }

    async fn write_instructions(&self, text: &str, revision: &str) -> rt::Result<AdapterMutationResult> {
        todo!()
    }

    fn list_marketplace_plugins<'a>(&'a self, marketplace: &'a str) -> Option<AdapterFuture<'a, Vec<MarketplacePluginEntry>>> {
        Some(Box::pin(async move { todo!() }))
    }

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

    async fn export_item(&self, id: &str) -> rt::Result<PortableItem> {
        todo!()
    }

    async fn import_item(&self, item: PortableItem, on_conflict: ProfileConflictPolicy) -> rt::Result<AdapterMutationResult> {
        todo!()
    }

    fn watch_paths(&self) -> Vec<String> {
        let claude_dir = &self.ctx.homes.claude_dir;
        vec![
            self.ctx.homes.claude_json.clone(),
            rt::path::join(&[claude_dir, "settings.json"]),
            rt::path::join(&[claude_dir, "CLAUDE.md"]),
            rt::path::join(&[claude_dir, "skills"]),
            rt::path::join(&[claude_dir, "commands"]),
            rt::path::join(&[claude_dir, "plugins", "installed_plugins.json"]),
            rt::path::join(&[claude_dir, "plugins", "known_marketplaces.json"]),
            rt::path::join(&[&self.stash.dir, AGENT]),
        ]
    }
}
