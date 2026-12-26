//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ConfigLayer.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::serde_json::JsonValue;
use crate::agent_host::adapters::codex::generated::protocol::v2::ConfigLayerSource;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ConfigLayer {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub name: ConfigLayerSource,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub version: String,
    pub config: JsonValue,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub disabled_reason: Option<String>,
}
