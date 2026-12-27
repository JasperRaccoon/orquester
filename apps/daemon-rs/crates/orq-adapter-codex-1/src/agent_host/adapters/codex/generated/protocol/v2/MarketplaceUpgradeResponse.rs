//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/MarketplaceUpgradeResponse.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::AbsolutePathBuf;
use crate::agent_host::adapters::codex::generated::protocol::v2::MarketplaceUpgradeErrorInfo;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct MarketplaceUpgradeResponse {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub selected_marketplaces: Vec<String>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub upgraded_roots: Vec<AbsolutePathBuf>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub errors: Vec<MarketplaceUpgradeErrorInfo>,
}
