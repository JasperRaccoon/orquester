//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/MarketplaceAddParams.ts
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct MarketplaceAddParams {
    pub source: String,
    #[serde(default, with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub ref_name: Option<Option<String>>,
    #[serde(default, with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub sparse_paths: Option<Option<Vec<String>>>,
}
