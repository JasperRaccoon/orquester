//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ModelProviderCapabilitiesReadResponse.ts
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ModelProviderCapabilitiesReadResponse {
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub namespace_tools: bool,
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub image_generation: bool,
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub web_search: bool,
}
