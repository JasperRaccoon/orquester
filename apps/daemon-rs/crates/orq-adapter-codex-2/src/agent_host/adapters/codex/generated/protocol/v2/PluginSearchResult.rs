//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/PluginSearchResult.ts
use serde::{Deserialize, Serialize};
use orq_adapter_codex_1::agent_host::adapters::codex::generated::protocol::AbsolutePathBuf;
use orq_adapter_codex_1::agent_host::adapters::codex::generated::protocol::v2::PluginSummary;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PluginSearchResult {
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub plugin: PluginSummary,
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub marketplace_name: String,
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub marketplace_path: Option<AbsolutePathBuf>,
}
