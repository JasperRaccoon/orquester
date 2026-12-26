//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/MarketplaceAddParams.ts
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct MarketplaceAddParams {
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub source: String,
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub ref_name: Option<Option<String>>,
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub sparse_paths: Option<Option<Vec<String>>>,
}
