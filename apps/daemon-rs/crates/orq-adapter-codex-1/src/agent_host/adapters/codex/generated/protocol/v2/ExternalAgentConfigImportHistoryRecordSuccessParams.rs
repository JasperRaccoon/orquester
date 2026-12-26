//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ExternalAgentConfigImportHistoryRecordSuccessParams.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::v2::ExternalAgentConfigMigrationItemType;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ExternalAgentConfigImportHistoryRecordSuccessParams {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub item_type: ExternalAgentConfigMigrationItemType,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub cwd: Option<String>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub source: Option<String>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub target: Option<String>,
    /// Original title for an imported session, when available.
    #[serde(deserialize_with = "crate::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub title: Option<Option<String>>,
}
