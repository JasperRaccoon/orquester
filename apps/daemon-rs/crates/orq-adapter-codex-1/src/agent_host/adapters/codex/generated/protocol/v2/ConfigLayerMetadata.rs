//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ConfigLayerMetadata.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::v2::ConfigLayerSource;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ConfigLayerMetadata {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub name: ConfigLayerSource,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub version: String,
}
