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
use rt::json::{self, Map, Value};
use rt::str16;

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

/// The trimmed text of a field that is a non-blank string.
fn text(entry: &Map<String, Value>, field: &str) -> Option<String> {
    json::non_empty(entry.get(field)?.as_str().map(str16::trim)).map(str::to_owned)
}

fn count(value: Option<&Value>) -> Option<i64> {
    json::num(value?).filter(|count| *count >= 0.0).map(|count| count as i64)
}

/// An entry's `source`.
struct Source {
    source_type: String,
    source_path: Option<String>,
    plugin_name: Option<String>,
}

fn source(entry: &Map<String, Value>) -> Source {
    let source = json::record(entry.get("source"));
    let field = |name: &str| text(source?, name);
    Source {
        source_type: field("type").unwrap_or_else(|| "unknown".to_owned()),
        source_path: field("path"),
        plugin_name: field("plugin_name"),
    }
}

/// The named entries of a list of the report.
fn named(list: &[Value]) -> impl Iterator<Item = (String, &Map<String, Value>)> {
    list.iter().filter_map(|raw| {
        let entry = raw.as_object()?;
        Some((text(entry, "name")?, entry))
    })
}

/// The parts of the report the adapter uses; `None` when `stdout` is not an inspect report.
pub fn parse_grok_inspect(stdout: &str) -> Option<GrokInspect> {
    let parsed = json::parse(stdout).ok()?;
    let list = |field: &str| json::get_array(&parsed, &[field]).map(Vec::as_slice);
    let mcp_servers = named(list("mcpServers")?).map(|(name, entry)| {
        let Source { source_type, source_path, plugin_name } = source(entry);
        InspectMcpServer { name, transport: text(entry, "transport"), source_type, source_path, plugin_name }
    });
    let skills = named(list("skills")?).map(|(name, entry)| {
        let Source { source_type, source_path: path, plugin_name } = source(entry);
        InspectSkill { name, description: text(entry, "description"), source_type, path, plugin_name }
    });
    let plugins = named(list("plugins").unwrap_or_default()).map(|(name, entry)| InspectPlugin {
        name,
        scope: text(entry, "scope"),
        path: text(entry, "path"),
        provides: json::record(entry.get("provides")).map(|provides| InspectPluginProvides {
            skills: count(provides.get("skills")),
            agents: count(provides.get("agents")),
            hooks: provides.get("hooks") == Some(&Value::Bool(true)),
            mcp_servers: count(provides.get("mcpServers")),
        }),
    });
    Some(GrokInspect { mcp_servers: mcp_servers.collect(), skills: skills.collect(), plugins: plugins.collect() })
}

#[cfg(test)]
#[path = "inspect_test.rs"]
mod inspect_test;
