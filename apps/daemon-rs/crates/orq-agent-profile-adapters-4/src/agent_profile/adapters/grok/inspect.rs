//! Port of apps/daemon/src/agent-profile/adapters/grok/inspect.ts
//!
//! `grok inspect --json`: what Grok itself says it loads (Grok 1.0.34). The adapter reads its own files directly; it asks Grok only for
//! what lives elsewhere and is Grok's own merge: MCP servers inherited from `~/.claude.json`, Cursor and trusted plugins, the discovered
//! plugins, and plugin-provided skills and commands.
//!
//! Observed on this host with a temp `GROK_HOME` (and in `test/fixtures/grok/12-cli-text/grok-inspect.json`):
//! - it never starts an MCP server (a server command that logs its start was not run);
//! - `mcpServers[].source.type` is `configToml`, `claudeJson` or `plugin` (`plugin_name` beside it); a server named in
//!   `disabled_mcp_servers` is still listed, with no flag; a `[mcp_servers.x] enabled = false` one is not;
//! - `skills[]` carries flat `commands/*.md` files too (their `source.path` ends in `.md` under a `commands/` directory) and
//!   `disabled: true` for a name in `[skills] disabled`;
//! - `plugins[].enabled` stays `true` for a plugin in `[plugins] disabled`, so the adapter computes on/off from `config.toml` itself.

/// An MCP server Grok loads.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct InspectMcpServer {
    pub name: String,
    pub transport: Option<String>,
    /// `unknown` when the report names none.
    pub source_type: String,
    pub source_path: Option<String>,
    pub plugin_name: Option<String>,
}

/// A skill or flat command Grok loads.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct InspectSkill {
    pub name: String,
    pub description: Option<String>,
    /// `unknown` when the report names none.
    pub source_type: String,
    pub path: Option<String>,
    pub plugin_name: Option<String>,
}

/// What a plugin ships: an absent count is one the report does not give.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct InspectPluginProvides {
    pub skills: Option<i64>,
    pub agents: Option<i64>,
    pub hooks: bool,
    pub mcp_servers: Option<i64>,
}

/// A plugin Grok discovered.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct InspectPlugin {
    pub name: String,
    pub scope: Option<String>,
    pub path: Option<String>,
    pub provides: Option<InspectPluginProvides>,
}

/// The parts of the report the adapter uses.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct GrokInspect {
    pub mcp_servers: Vec<InspectMcpServer>,
    pub skills: Vec<InspectSkill>,
    pub plugins: Vec<InspectPlugin>,
}

/// The parts of the report the adapter uses; `None` when `stdout` is not an inspect report.
pub fn parse_grok_inspect(stdout: &str) -> Option<GrokInspect> {
    todo!()
}
