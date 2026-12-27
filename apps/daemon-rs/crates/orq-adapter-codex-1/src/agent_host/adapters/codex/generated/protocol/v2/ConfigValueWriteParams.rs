//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ConfigValueWriteParams.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::serde_json::JsonValue;
use crate::agent_host::adapters::codex::generated::protocol::v2::MergeStrategy;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ConfigValueWriteParams {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub key_path: String,
    pub value: JsonValue,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub merge_strategy: MergeStrategy,
    /// Path to the config file to write; defaults to the user's `config.toml` when omitted.
    #[serde(deserialize_with = "crate::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub file_path: Option<Option<String>>,
    #[serde(deserialize_with = "crate::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub expected_version: Option<Option<String>>,
}
