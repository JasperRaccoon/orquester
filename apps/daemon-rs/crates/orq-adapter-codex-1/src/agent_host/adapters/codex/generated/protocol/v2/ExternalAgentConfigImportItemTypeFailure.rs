//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ExternalAgentConfigImportItemTypeFailure.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::v2::ExternalAgentConfigMigrationItemType;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ExternalAgentConfigImportItemTypeFailure {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub item_type: ExternalAgentConfigMigrationItemType,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub error_type: Option<String>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub sub_error_type: Option<String>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub failure_stage: String,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub message: String,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub cwd: Option<String>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub source: Option<String>,
}
