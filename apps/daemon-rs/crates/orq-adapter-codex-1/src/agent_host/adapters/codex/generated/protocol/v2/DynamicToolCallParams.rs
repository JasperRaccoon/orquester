//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/DynamicToolCallParams.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::serde_json::JsonValue;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct DynamicToolCallParams {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub thread_id: String,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub turn_id: String,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub call_id: String,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub namespace: Option<String>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub tool: String,
    pub arguments: JsonValue,
}
