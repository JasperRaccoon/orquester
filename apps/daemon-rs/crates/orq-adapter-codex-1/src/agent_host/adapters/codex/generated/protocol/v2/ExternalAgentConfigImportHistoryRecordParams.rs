//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ExternalAgentConfigImportHistoryRecordParams.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::v2::ExternalAgentConfigImportHistoryRecordTypeResultParams;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ExternalAgentConfigImportHistoryRecordParams {
    /// Opaque provider identifier for the externally completed import.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub provider_id: String,
    /// Completed results grouped by imported item type.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub item_type_results: Vec<ExternalAgentConfigImportHistoryRecordTypeResultParams>,
}
