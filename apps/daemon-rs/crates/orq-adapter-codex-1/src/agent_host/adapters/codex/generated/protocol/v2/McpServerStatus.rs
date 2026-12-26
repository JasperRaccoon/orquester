//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/McpServerStatus.ts
use serde::{Deserialize, Serialize};
use indexmap::IndexMap;
use crate::agent_host::adapters::codex::generated::protocol::{McpServerInfo, Resource, ResourceTemplate, Tool};
use crate::agent_host::adapters::codex::generated::protocol::v2::{McpAuthStatus, McpServerConnectionStatus};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct McpServerStatus {
    pub name: String,
    /// Current thread-runtime connection state; null when unavailable or the configuration changed.
    pub runtime_status: Option<McpServerConnectionStatus>,
    pub plugin_id: Option<String>,
    pub server_info: Option<McpServerInfo>,
    pub tools: IndexMap<String, Tool>,
    /// Tool discovery failed and no catalog was returned.
    /// Null when a catalog is returned, including cached or empty catalogs.
    pub tools_error: Option<String>,
    pub resources: Vec<Resource>,
    pub resource_templates: Vec<ResourceTemplate>,
    pub auth_status: McpAuthStatus,
}
