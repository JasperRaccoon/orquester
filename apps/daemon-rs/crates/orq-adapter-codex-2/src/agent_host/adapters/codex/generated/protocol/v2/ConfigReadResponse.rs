//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ConfigReadResponse.ts
use serde::{Deserialize, Serialize};
use indexmap::IndexMap;
use orq_adapter_codex_1::agent_host::adapters::codex::generated::protocol::v2::{Config, ConfigLayer, ConfigLayerMetadata};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ConfigReadResponse {
    pub config: Config,
    pub origins: IndexMap<String, ConfigLayerMetadata>,
    pub layers: Option<Vec<ConfigLayer>>,
}
