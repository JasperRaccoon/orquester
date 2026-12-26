//! Port of apps/daemon/src/agent-profile/adapters/claude/plugins.ts
//!
//! Claude's plugin bookkeeping, read-only: `plugins/installed_plugins.json` (v2), `plugins/known_marketplaces.json`, each plugin's
//! manifest and what it ships. Installing, uninstalling and marketplace changes go through the `claude plugin` CLI (the adapter), never
//! through these files.
use indexmap::IndexMap;
use orq_agent_profile_infra_1::agent_profile::adapters::types::{PluginFetchSource, PluginSource};
use orq_api_5::api_pkg::{MarketplaceSource, PluginProvidesKind};
use rt::json::{Map, Value};
use serde::{Deserialize, Serialize};

/// One user-scope record of `installed_plugins.json`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InstalledPlugin {
    /// `name@marketplace`.
    pub id: String,
    pub name: String,
    /// Empty when the id names none.
    pub marketplace: String,
    pub install_path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// The raw record (display and revision).
    pub record: Map<String, Value>,
}

/// The user-scope plugins of an `installed_plugins.json` text, sorted by id (global only: project/local records are another scope).
/// Fails when the file does not parse or is not the v2 shape.
pub fn parse_installed_plugins(text: &str) -> rt::Result<Vec<InstalledPlugin>> {
    todo!()
}

/// One `known_marketplaces.json` entry.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KnownMarketplace {
    pub name: String,
    /// Claude's own source object (`{source: "github", repo}`, …).
    pub source: Map<String, Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub install_location: Option<String>,
}

/// The marketplaces, sorted by name. Fails when the text does not parse or is not an object.
pub fn parse_known_marketplaces(text: &str) -> rt::Result<Vec<KnownMarketplace>> {
    todo!()
}

/// Claude's marketplace source object as the wire's `MarketplaceSource`.
pub fn to_marketplace_source(source: &Map<String, Value>) -> MarketplaceSource {
    todo!()
}

/// The source argument `claude plugin marketplace add` parses (2.1.280): `owner/repo[#ref]`, a git URL `[#ref]`, or an absolute path.
pub fn marketplace_source_arg(source: &MarketplaceSource) -> String {
    todo!()
}

/// One plugin of a marketplace's catalogue.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MarketplaceCatalogEntry {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
}

/// A marketplace's catalogue: `<install_location>/.claude-plugin/marketplace.json` `plugins[]`.
pub async fn read_marketplace_catalog(install_location: &str) -> rt::Result<Vec<MarketplaceCatalogEntry>> {
    todo!()
}

/// `<install_path>/.claude-plugin/plugin.json`; `None` when missing or unreadable.
pub async fn read_plugin_manifest(install_path: &str) -> Option<Map<String, Value>> {
    todo!()
}

/// The MCP servers a plugin ships: `<install_path>/.mcp.json` (either `{mcpServers: {…}}` or the servers map itself) plus an inline
/// `mcpServers` object in the manifest. Unreadable files contribute nothing.
pub async fn read_plugin_mcp_servers(install_path: &str, manifest: Option<&Map<String, Value>>) -> IndexMap<String, Map<String, Value>> {
    todo!()
}

/// How many of each kind a plugin ships: `PluginView.provides`.
pub type PluginProvides = IndexMap<PluginProvidesKind, i64>;

/// The counts [`plugin_provides`]'s caller already scanned.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct ScannedPluginCounts {
    pub skills: i64,
    pub commands: i64,
    pub mcp_servers: i64,
}

/// What a plugin ships: the counts the caller already scanned, plus its agents and hook handlers counted from its directory. Zero counts
/// are left out.
pub async fn plugin_provides(install_path: &str, scanned: ScannedPluginCounts) -> PluginProvides {
    todo!()
}

/// [`claude_plugin_source`]'s answer: a `PluginSourceLocation` without the marketplace's checkout.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClaudePluginSource {
    pub version: Option<String>,
    pub source: PluginSource,
}

/// Where `plugin` of a known marketplace lives before it is installed (approval-card previews): the catalogue entry's `source`, a path
/// inside the checkout (`./plugins/x`, or a bare name under `metadata.pluginRoot`), else a source the CLI fetches at install (`github`,
/// `url`, `git-subdir`, …). `catalog_file` defaults to `.claude-plugin/marketplace.json`. Fails when the catalogue cannot be read or does
/// not list it, or when a path leaves the checkout.
pub async fn claude_plugin_source(install_location: &str, plugin: &str, catalog_file: Option<&str>) -> rt::Result<ClaudePluginSource> {
    todo!()
}

/// A catalogue entry's object `source` as something a git clone fetches: `github` (`repo`), `url` / `git` (a repository URL), `git-subdir`
/// (`url` + `path`), each with an optional `ref`. Anything else (`npm`, `pip`, …) is not a repository: `None`. The URL is checked by the
/// clone's own URL rules, not here.
pub fn claude_plugin_fetch(source: &Map<String, Value>) -> Option<PluginFetchSource> {
    todo!()
}

/// The catalogue files a marketplace checkout may carry, in the order they are tried (Claude's, then Grok's).
const CATALOG_FILES: [&str; 2] = [".claude-plugin/marketplace.json", ".grok-plugin/marketplace.json"];

/// [`claude_plugin_source`] over whichever catalogue the checkout carries ([`CATALOG_FILES`], same format). Fails when there is none or
/// it does not list the plugin.
pub async fn catalog_plugin_source(root: &str, plugin: &str) -> rt::Result<ClaudePluginSource> {
    todo!()
}
