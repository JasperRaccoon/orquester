//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/PluginSearchResponse.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::v2::PluginSearchResult;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PluginSearchResponse {
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub data: Vec<PluginSearchResult>,
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub next_cursor: Option<String>,
}
