//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/McpToolCallResult.ts
use serde::{Deserialize, Serialize};
use ::serde_json::Value;
use crate::agent_host::adapters::codex::generated::protocol::serde_json::JsonValue;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct McpToolCallResult {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub content: Vec<JsonValue>,
    pub structured_content: Option<JsonValue>,
    #[serde(rename = "_meta")]
    pub _meta: Option<JsonValue>,
    /// What this build does not know, as it came.
    #[serde(flatten)]
    pub extra: ::serde_json::Map<String, Value>,
}
