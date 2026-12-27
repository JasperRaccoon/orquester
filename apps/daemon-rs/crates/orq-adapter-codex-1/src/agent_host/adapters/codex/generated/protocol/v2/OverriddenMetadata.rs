//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/OverriddenMetadata.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::serde_json::JsonValue;
use crate::agent_host::adapters::codex::generated::protocol::v2::ConfigLayerMetadata;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct OverriddenMetadata {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub message: String,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub overriding_layer: ConfigLayerMetadata,
    pub effective_value: JsonValue,
}
