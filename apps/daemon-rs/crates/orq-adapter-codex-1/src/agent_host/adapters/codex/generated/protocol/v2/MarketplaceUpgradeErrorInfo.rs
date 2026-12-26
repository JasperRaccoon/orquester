//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/MarketplaceUpgradeErrorInfo.ts
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct MarketplaceUpgradeErrorInfo {
    pub marketplace_name: String,
    pub message: String,
}
