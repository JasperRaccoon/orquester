//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/McpServerEventStreamStartParams.ts
use serde::{Deserialize, Serialize};
use orq_adapter_codex_1::agent_host::adapters::codex::generated::protocol::serde_json::JsonValue;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct McpServerEventStreamStartParams {
    pub thread_id: String,
    pub server: String,
    pub subscription_id: String,
    pub name: String,
    pub arguments: JsonValue,
    #[serde(rename = "_meta", default, with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub _meta: Option<Option<JsonValue>>,
}
