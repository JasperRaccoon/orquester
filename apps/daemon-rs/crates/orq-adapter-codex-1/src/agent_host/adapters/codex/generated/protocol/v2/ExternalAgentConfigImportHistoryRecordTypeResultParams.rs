//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ExternalAgentConfigImportHistoryRecordTypeResultParams.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::v2::{ExternalAgentConfigImportHistoryRecordSuccessParams, ExternalAgentConfigImportItemTypeFailure, ExternalAgentConfigMigrationItemType};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ExternalAgentConfigImportHistoryRecordTypeResultParams {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub item_type: ExternalAgentConfigMigrationItemType,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub successes: Vec<ExternalAgentConfigImportHistoryRecordSuccessParams>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub failures: Vec<ExternalAgentConfigImportItemTypeFailure>,
}
