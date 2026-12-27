//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/McpToolCallAppContext.ts
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct McpToolCallAppContext {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub connector_id: String,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub link_id: Option<String>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub resource_uri: Option<String>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub app_name: Option<String>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub action_name: Option<String>,
}
