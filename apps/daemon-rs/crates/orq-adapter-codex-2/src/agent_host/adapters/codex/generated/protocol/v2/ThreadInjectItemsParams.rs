//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ThreadInjectItemsParams.ts
use serde::{Deserialize, Serialize};
use orq_adapter_codex_1::agent_host::adapters::codex::generated::protocol::serde_json::JsonValue;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ThreadInjectItemsParams {
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub thread_id: String,
    /// Raw Responses API items to append to the thread's model-visible history.
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub items: Vec<JsonValue>,
}
