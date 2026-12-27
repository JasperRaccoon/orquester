//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ConfigEdit.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::serde_json::JsonValue;
use crate::agent_host::adapters::codex::generated::protocol::v2::MergeStrategy;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ConfigEdit {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub key_path: String,
    pub value: JsonValue,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub merge_strategy: MergeStrategy,
}
