//! Port of apps/daemon/src/agent-host/boxes/mcp-plan.ts
//!
//! Box MCP bridge: what happens to each MCP server a box chat's CLI is configured with (spec 2026-10-19 §8.4).
//!
//! - **Bridged** (the default for anything that must run, or reach, HERE): a stdio server, whose command and secrets stay on the
//!   host; an HTTP server on host loopback, which the box cannot reach; an HTTP server whose headers are secrets. The box's config
//!   names `orq-agent mcp-bridge <serverId>` instead, under the SAME name, so the agent sees exactly the tools it sees on the host.
//! - **In box**: a server the owner switched to "Run in box". Its secrets reach the box in process env only (each CLI's adapter does
//!   that its own way).
//! - **Direct**: an internet HTTP server without secret headers, reached from the box as configured.
//!
//! Pure: the per-CLI readers turn each config shape into a [`McpServerSpec`] and each adapter writes the plan back in its own format.
use super::mcp_bridge_registry::McpBridgeTarget;
use indexmap::{IndexMap, IndexSet};
use orq_api_5::api_pkg::BoxSysInfo;
use serde_json::Value;

rt::string_enum! {
    /// [`McpServerSpec::transport`].
    pub enum McpServerTransport { Stdio = "stdio", Http = "http", Sse = "sse" }
}

/// One MCP server, whatever CLI config it was read from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct McpServerSpec {
    pub name: String,
    pub transport: McpServerTransport,
    pub command: Option<String>,
    pub args: Option<Vec<String>>,
    pub env: Option<IndexMap<String, String>>,
    pub cwd: Option<String>,
    pub url: Option<String>,
    pub headers: Option<IndexMap<String, String>>,
}
impl McpServerSpec {
    /// `{ name, transport }`: every optional field absent.
    pub fn new(name: impl Into<String>, transport: McpServerTransport) -> Self {
        Self { name: name.into(), transport, command: None, args: None, env: None, cwd: None, url: None, headers: None }
    }
}

/// A server that stays on this machine, and its stand-in in the box.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct McpBridgedServer {
    pub name: String,
    pub server_id: String,
    pub target: McpBridgeTarget,
    /// What the box's config runs instead.
    pub command: String,
    pub args: Vec<String>,
}

/// What [`plan_mcp_bridges`] decides, each list in the servers' order.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct McpBridgePlan {
    pub bridged: Vec<McpBridgedServer>,
    pub in_box: Vec<McpServerSpec>,
    pub direct: Vec<McpServerSpec>,
}

/// True for a URL whose host is this machine's loopback (or the any-address).
pub fn is_loopback_url(url: &str) -> bool {
    todo!()
}

/// What [`mcp_bridge_argv`] answers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct McpBridgeArgv {
    pub command: String,
    pub args: Vec<String>,
}

/// The argv a box config runs for a bridged server: `sys.agent_path` with `mcp-bridge <serverId>`.
pub fn mcp_bridge_argv(sys: &BoxSysInfo, server_id: &str) -> McpBridgeArgv {
    McpBridgeArgv { command: sys.agent_path.clone(), args: vec!["mcp-bridge".to_owned(), server_id.to_owned()] }
}

/// The second argument of [`plan_mcp_bridges`].
#[derive(Clone, Copy, Debug)]
pub struct PlanMcpBridgesInput<'a> {
    /// The names of the servers the owner switched to "Run in box".
    pub run_in_box: &'a IndexSet<String>,
    /// Only `agent_path` is read.
    pub sys: &'a BoxSysInfo,
}

/// Plan every server. A server the box's config cannot express (a stdio server without a command) is left as it is.
pub fn plan_mcp_bridges(servers: &[McpServerSpec], input: PlanMcpBridgesInput<'_>) -> McpBridgePlan {
    todo!()
}

// Readers: each CLI's config shape → McpServerSpec

/// A Claude `mcpServers` entry (`.claude.json`, `.mcp.json`, `--mcp-config`).
pub fn claude_mcp_spec(name: &str, def: &Value) -> Option<McpServerSpec> {
    todo!()
}

/// A Codex / Grok `mcp_servers.<name>` table (`config.toml`, Codex's `config/read`). `env_vars` / `bearer_token_env_var` name
/// variables of the CLI's own environment, read from `process_env` (TS default: an empty one).
pub fn toml_mcp_spec(name: &str, entry: &Value, process_env: &IndexMap<String, String>) -> Option<McpServerSpec> {
    todo!()
}

/// An OpenCode `mcp.<name>` entry (`type: "local" | "remote"`).
pub fn open_code_mcp_spec(name: &str, entry: &Value) -> Option<McpServerSpec> {
    todo!()
}
