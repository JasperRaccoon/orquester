//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/McpResourceReadParams.ts
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct McpResourceReadParams {
    #[serde(default, with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<Option<String>>,
    /// Originating MCP tool call used to select the resource's app.
    #[serde(default, with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub origin_call_id: Option<Option<String>>,
    pub server: String,
    pub uri: String,
    #[serde(default, with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub connector_id: Option<Option<String>>,
}
