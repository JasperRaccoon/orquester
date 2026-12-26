//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ConfigReadResponse.ts
use serde::{Deserialize, Serialize};
use indexmap::IndexMap;
use orq_adapter_codex_1::agent_host::adapters::codex::generated::protocol::v2::{Config, ConfigLayer, ConfigLayerMetadata};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ConfigReadResponse {
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub config: Config,
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub origins: IndexMap<String, ConfigLayerMetadata>,
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub layers: Option<Vec<ConfigLayer>>,
}
