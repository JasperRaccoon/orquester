//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/McpServerStatus.ts
use serde::{Deserialize, Serialize};
use indexmap::IndexMap;
use crate::agent_host::adapters::codex::generated::protocol::{McpServerInfo, Resource, ResourceTemplate, Tool};
use crate::agent_host::adapters::codex::generated::protocol::v2::{McpAuthStatus, McpServerConnectionStatus};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct McpServerStatus {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub name: String,
    /// Current thread-runtime connection state; null when unavailable or the configuration changed.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub runtime_status: Option<McpServerConnectionStatus>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub plugin_id: Option<String>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub server_info: Option<McpServerInfo>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub tools: IndexMap<String, Tool>,
    /// Tool discovery failed and no catalog was returned.
    /// Null when a catalog is returned, including cached or empty catalogs.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub tools_error: Option<String>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub resources: Vec<Resource>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub resource_templates: Vec<ResourceTemplate>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub auth_status: McpAuthStatus,
}
