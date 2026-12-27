//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/PluginListResponse.ts
use serde::{Deserialize, Serialize};
use orq_adapter_codex_1::agent_host::adapters::codex::generated::protocol::v2::{MarketplaceLoadErrorInfo, PluginMarketplaceEntry};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PluginListResponse {
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub marketplaces: Vec<PluginMarketplaceEntry>,
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub marketplace_load_errors: Vec<MarketplaceLoadErrorInfo>,
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub featured_plugin_ids: Vec<String>,
}
