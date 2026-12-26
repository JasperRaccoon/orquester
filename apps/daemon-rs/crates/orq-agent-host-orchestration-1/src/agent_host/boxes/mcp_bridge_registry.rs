//! Port of apps/daemon/src/agent-host/boxes/mcp-bridge-registry.ts
//!
//! Box MCP bridge: the per-box registry of bridged servers (spec 2026-10-19 §8.4), shared by its two halves:
//!
//! - the AGENT HOST writes one entry per bridged server at a box launch: the server's real definition (command, args, cwd, env, or a
//!   URL and headers) with its secrets resolved ON THIS MACHINE; the box's CLI config names only `orq-agent mcp-bridge <serverId>`;
//! - the DAEMON's `mcp-bridge` channel handler (`boxes/remote/mcp_bridge.rs`) reads the entry the box's `orq-agent` names and runs
//!   the real server here.
//!
//! Files, not memory: the entry outlives a daemon restart (the box's CLI keeps running and its bridge reconnects), and the two halves
//! are two processes. `<appdir>/daemon/boxes/mcp-bridge/<boxId>/<serverId>.json`, the directories 0700 and each entry 0600, written
//! atomically. A box can only ever name the entries of its own directory, and a `serverId` is 24 random bytes.
use indexmap::IndexMap;
use rt::Result;
use serde::Serialize;
use serde_json::Value;

pub const MCP_BRIDGE_ENTRY_VERSION: i64 = 1;

/// A stdio server run on this machine, its stdio piped to the box. Serialises with `transport: "stdio"` first.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(tag = "transport", rename = "stdio")]
pub struct McpBridgeStdioTarget {
    pub command: String,
    pub args: Vec<String>,
    /// Host path. Absent: the daemon user's home.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    /// The server's own env (secrets resolved here); layered over a minimal host env.
    pub env: IndexMap<String, String>,
}

rt::string_enum! {
    /// [`McpBridgeHttpTarget::transport`].
    pub enum McpBridgeHttpTransport { Http = "http", Sse = "sse" }
}

/// An HTTP MCP server reached from this machine (a loopback one, or one whose headers are secrets).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct McpBridgeHttpTarget {
    pub transport: McpBridgeHttpTransport,
    pub url: String,
    pub headers: IndexMap<String, String>,
}

/// The real server behind a bridge.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(untagged)]
pub enum McpBridgeTarget {
    Stdio(McpBridgeStdioTarget),
    Http(McpBridgeHttpTarget),
}

/// One entry file. Read back with [`parse_mcp_bridge_entry`] only.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct McpBridgeEntry {
    /// [`MCP_BRIDGE_ENTRY_VERSION`].
    pub version: i64,
    pub box_id: String,
    pub server_id: String,
    /// The server's config name, for logs and the bridge's own errors.
    pub name: String,
    /// The chat that registered it (its launch removes it at the session's end).
    pub thread_id: String,
    pub target: McpBridgeTarget,
    pub created_at: String,
}

/// Whether `value` is spelled like a server id (TS's `unknown` argument: anything but a string is not one).
pub fn is_mcp_bridge_id(value: &str) -> bool {
    rt::re!(r"^[A-Za-z0-9_-]{8,128}$").test(value)
}

/// A fresh, unguessable server id.
pub fn new_mcp_bridge_server_id() -> String {
    todo!()
}

/// The directory of a box's entries. `Err` ("Not a box id.") for an id that is not one path segment.
pub fn mcp_bridge_box_dir(appdir: &str, box_id: &str) -> Result<String> {
    todo!()
}

/// An entry read back from disk, field-wise; `None` for anything else.
pub fn parse_mcp_bridge_entry(value: &Value) -> Option<McpBridgeEntry> {
    todo!()
}

/// Write one entry (0600, atomic, in a 0700 directory).
pub async fn write_mcp_bridge_entry(appdir: &str, entry: &McpBridgeEntry) -> Result<()> {
    todo!()
}

/// The entry a box names, or `None` (unknown id, another box's, unreadable).
pub async fn read_mcp_bridge_entry(appdir: &str, box_id: &str, server_id: &str) -> Option<McpBridgeEntry> {
    todo!()
}

/// Remove entries (a launch's own, at its session's end). Missing ones are fine; `Err` only for a bad box id.
pub async fn remove_mcp_bridge_entries(appdir: &str, box_id: &str, server_ids: &[String]) -> Result<()> {
    todo!()
}
