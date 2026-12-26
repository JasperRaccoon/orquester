//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/MarketplaceInterface.ts
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct MarketplaceInterface {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub display_name: Option<String>,
}
