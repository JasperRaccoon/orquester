//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/DynamicToolCallResponse.ts
use serde::{Deserialize, Serialize};
use orq_adapter_codex_1::agent_host::adapters::codex::generated::protocol::v2::DynamicToolCallOutputContentItem;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct DynamicToolCallResponse {
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub content_items: Vec<DynamicToolCallOutputContentItem>,
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub success: bool,
}
