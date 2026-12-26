//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/McpServerEventStreamStartParams.ts
use serde::{Deserialize, Serialize};
use orq_adapter_codex_1::agent_host::adapters::codex::generated::protocol::serde_json::JsonValue;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct McpServerEventStreamStartParams {
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub thread_id: String,
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub server: String,
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub subscription_id: String,
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub name: String,
    pub arguments: JsonValue,
    #[serde(rename = "_meta", deserialize_with = "orq_adapter_codex_1::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub _meta: Option<Option<JsonValue>>,
}
