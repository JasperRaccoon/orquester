//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/McpServerInfo.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::serde_json::JsonValue;

/// Presentation metadata advertised by an initialized MCP server.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct McpServerInfo {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub name: String,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub title: Option<String>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub version: String,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub description: Option<String>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub icons: Option<Vec<JsonValue>>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub website_url: Option<String>,
}
