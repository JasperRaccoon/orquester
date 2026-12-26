//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/PluginInstalledResponse.ts
use serde::{Deserialize, Serialize};
use orq_adapter_codex_1::agent_host::adapters::codex::generated::protocol::v2::{MarketplaceLoadErrorInfo, PluginMarketplaceEntry};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PluginInstalledResponse {
    pub marketplaces: Vec<PluginMarketplaceEntry>,
    pub marketplace_load_errors: Vec<MarketplaceLoadErrorInfo>,
}
