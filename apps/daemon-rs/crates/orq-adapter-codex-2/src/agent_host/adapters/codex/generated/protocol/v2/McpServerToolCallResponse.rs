//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/McpServerToolCallResponse.ts
use serde::{Deserialize, Serialize};
use orq_adapter_codex_1::agent_host::adapters::codex::generated::protocol::serde_json::JsonValue;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct McpServerToolCallResponse {
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub content: Vec<JsonValue>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub structured_content: Option<JsonValue>,
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field", skip_serializing_if = "Option::is_none")]
    pub is_error: Option<bool>,
    #[serde(rename = "_meta", skip_serializing_if = "Option::is_none")]
    pub _meta: Option<JsonValue>,
}
