//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/MarketplaceRemoveParams.ts
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct MarketplaceRemoveParams {
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub marketplace_name: String,
}
