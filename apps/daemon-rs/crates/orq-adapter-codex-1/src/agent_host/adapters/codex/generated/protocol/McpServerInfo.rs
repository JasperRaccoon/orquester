//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/McpServerInfo.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::serde_json::JsonValue;

/// Presentation metadata advertised by an initialized MCP server.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct McpServerInfo {
    pub name: String,
    pub title: Option<String>,
    pub version: String,
    pub description: Option<String>,
    pub icons: Option<Vec<JsonValue>>,
    pub website_url: Option<String>,
}
