//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/MarketplaceUpgradeParams.ts
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct MarketplaceUpgradeParams {
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub marketplace_name: Option<Option<String>>,
}
