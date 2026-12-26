//! Port of apps/daemon/src/agent-profile/adapters/grok/index.ts
//!
//! Agent profile: Grok Build (1.0.34) adapter: every read and write of `~/.grok` the profile makes (spec §3, §4.6 "Grok").
//!
//! What lives where, and how "off" works:
//!
//! | Kind | Own items | Inherited (listed, not editable here) | Off |
//! |---|---|---|---|
//! | instructions | `AGENTS.md`; a dead `GROK.md` (Grok never reads it) is offered for migration | none | none |
//! | mcp | `[mcp_servers.<n>]` in `config.toml` | `~/.claude.json` `mcpServers`, Cursor, trusted plugins' `.mcp.json`, from `grok inspect --json` | `disabled_mcp_servers` (+ `enabled = false` on an own entry), as `grok mcp disable` writes it; works for inherited servers too and affects Grok only |
//! | skill | `skills/<n>/SKILL.md` | `~/.claude/skills`, `~/.agents/skills`, plugin skills, `bundled/skills` | `[skills] disabled` (by name) |
//! | command | `commands/<n>.md` (flat) | `~/.claude/commands`, `~/.agents/commands`, plugin commands | `[skills] disabled`: Grok loads commands as skills (verified: `grok inspect` marks a command named there `disabled`) |
//! | plugin | installed plugins, `plugins/*` | plugins found under `~/.claude` | `[plugins] enabled` / `disabled` (plugins are off unless listed in `enabled`: verified) |
//! | marketplace | `[[marketplace.sources]]` | `extraKnownMarketplaces` in `settings.json` (read-only) | none |
//! | hook | handlers in `hooks/*.json`; new ones in `hooks/profile.json` | none | stash (Grok has no per-hook off in its files) |
//!
//! Deliberate deviations from the spec's "through `grok …`", each observed against the real CLI on a temp `GROK_HOME`:
//! - MCP create/edit/delete and every on/off write `config.toml` through `toml_patch.rs`, never `grok mcp add|remove|enable|disable`:
//!   `grok mcp add` takes env values and headers on argv (credentials must stay out of process arguments), and every `grok` config write
//!   rewrites the whole file, dropping its comments. Plugin on/off is the same `[plugins]` list edit `grok plugin enable|disable` makes,
//!   done comment-preserving.
//! - Plugin install/uninstall and marketplace add/remove do run `grok plugin …` (they clone, fetch and keep
//!   `installed-plugins/registry.json`); the file is backed up first and a note says so when Grok's rewrite dropped comments. Uninstall
//!   never passes `--confirm`: Grok removes a whole install, so with it deleting one of several plugins installed from one source silently
//!   uninstalls the others too. Such plugins are listed not deletable.
//! - `[[hooks.<Event>]]` tables in `config.toml` are listed read-only: they run, but Grok's own inspect flags `hooks` as an unknown config
//!   key, so the profile does not write them.
//!
//! `grok inspect --json` runs with `GROK_HOME`/`HOME` = the daemon user's own and `cwd` = `~/.grok` (so no project layer joins in); it
//! never starts an MCP server. Its answer is cached 10 s and dropped after every write. When it fails, inherited MCP servers are read from
//! `~/.claude.json` alone and those items, and every plugin, carry an `inspect-failed` warning (the snapshot has no file to blame, so no
//! `file_errors` entry).
//!
//! `[compat.claude] hooks` (kept `false` by the host: Claude's hooks would double-report status) and the per-thread `GROK_CONFIG_PATH`
//! overlay are never touched.
pub mod hooks;
pub mod inspect;
pub mod toml_patch;

use async_trait::async_trait;
use inspect::GrokInspect;
use orq_agent_profile_infra_1::agent_profile::adapters::types::{
    AdapterFuture, AdapterMutationResult, AdapterSnapshot, KeepBothRequest, KeepBothTaken, PluginSourceLocation, PortableItem, ProfileAdapter,
    ProfileAdapterContext,
};
use orq_agent_profile_infra_2::agent_profile::infra::{ProfileBackups, ProfileStash, RunAgentCliFn, SecretDigester, run_agent_cli_or_throw};
use orq_api_5::api_pkg::{
    AgentProfileAgentId, MarketplacePluginEntry, ProfileConflictPolicy, ProfileInstructionsResponse, ProfileItemDetail, ProfileItemDraft,
};
use rt::Result;
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

const AGENT: &str = "grok";
/// How long one `grok inspect --json` answer is reused (dropped after every write).
const GROK_INSPECT_TTL_MS: i64 = 10_000;

/// Deadlines of the `grok` runs, in ms.
mod timeouts {
    pub const INSPECT: i64 = 30_000;
    pub const LIST: i64 = 60_000;
    pub const INSTALL: i64 = 180_000;
    pub const UNINSTALL: i64 = 60_000;
    pub const MARKETPLACE_ADD: i64 = 180_000;
    pub const MARKETPLACE_REMOVE: i64 = 120_000;
}

/// Orquester's own status hooks: listed, locked, never written.
const GROK_ORQUESTER_HOOK_FILE: &str = "orquester.json";
/// Where hooks created from the panel go.
const GROK_PROFILE_HOOK_FILE: &str = "profile.json";
const CONFIG_TOML: &str = "config.toml";

/// One `grok inspect --json` run: no `data` means `error` says why.
#[derive(Clone, Debug, Default)]
struct InspectResult {
    data: Option<GrokInspect>,
    error: Option<String>,
}

/// An inspect answer and when it was asked for (ms).
#[derive(Clone, Debug)]
struct InspectCache {
    at: i64,
    result: InspectResult,
}

/// What [`GrokProfileAdapter::new`] takes next to the context.
#[derive(Clone)]
pub struct GrokProfileAdapterDeps {
    pub backups: Rc<ProfileBackups>,
    pub stash: Rc<ProfileStash>,
    /// Default: [`run_agent_cli_or_throw`].
    pub run_cli: Option<RunAgentCliFn>,
    /// The CLI's binary as the registry resolves it NOW, asked where TS reads `this.ctx.bin` (a getter there, a value in the Rust
    /// context). Default: the context's `bin`.
    pub bin: Option<Rc<dyn Fn() -> Option<String>>>,
}
impl GrokProfileAdapterDeps {
    /// `{ backups, stash }`.
    pub fn new(backups: Rc<ProfileBackups>, stash: Rc<ProfileStash>) -> Self {
        Self { backups, stash, run_cli: None, bin: None }
    }
}

/// Grok's [`ProfileAdapter`], used as `Rc<dyn ProfileAdapter>`. Between calls it keeps only the last inspect answer.
pub struct GrokProfileAdapter {
    /// Itself, for the inspect run that outlives the call that started it.
    this: Weak<Self>,
    ctx: ProfileAdapterContext,
    backups: Rc<ProfileBackups>,
    stash: Rc<ProfileStash>,
    run_cli: RunAgentCliFn,
    bin: Rc<dyn Fn() -> Option<String>>,
    /// Keyed digests of MCP secret values for revisions (never the values themselves).
    secrets: SecretDigester,
    inspect_cache: RefCell<Option<InspectCache>>,
    inspect_in_flight: RefCell<Option<rt::Promise<InspectResult>>>,
    /// Bumped by every write: an inspect started before it never answers or caches for after it.
    inspect_generation: Cell<u64>,
}

impl GrokProfileAdapter {
    /// `new GrokProfileAdapter(ctx, deps)`: reads and runs nothing yet.
    pub fn new(ctx: ProfileAdapterContext, deps: GrokProfileAdapterDeps) -> Rc<Self> {
        let fixed_bin = ctx.bin.clone();
        Rc::new_cyclic(|this| Self {
            this: this.clone(),
            ctx,
            backups: deps.backups,
            stash: deps.stash,
            run_cli: deps.run_cli.unwrap_or_else(|| Rc::new(|run| Box::pin(run_agent_cli_or_throw(run)))),
            bin: deps.bin.unwrap_or_else(|| Rc::new(move || fixed_bin.clone())),
            secrets: SecretDigester::new(),
            inspect_cache: RefCell::default(),
            inspect_in_flight: RefCell::default(),
            inspect_generation: Cell::new(0),
        })
    }
}

#[async_trait(?Send)]
impl ProfileAdapter for GrokProfileAdapter {
    fn agent(&self) -> AgentProfileAgentId {
        AgentProfileAgentId::Grok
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

    async fn read_instructions(&self) -> Result<ProfileInstructionsResponse> {
        todo!()
    }

    async fn write_instructions(&self, text: &str, revision: &str) -> Result<AdapterMutationResult> {
        todo!()
    }

    fn migrate_legacy_instructions<'a>(&'a self, revision: &'a str) -> Option<AdapterFuture<'a, AdapterMutationResult>> {
        Some(Box::pin(async move { todo!() }))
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

    async fn export_item(&self, id: &str) -> Result<PortableItem> {
        todo!()
    }

    async fn import_item(&self, item: PortableItem, on_conflict: ProfileConflictPolicy) -> Result<AdapterMutationResult> {
        todo!()
    }

    fn watch_paths(&self) -> Vec<String> {
        todo!()
    }
}
