//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ExternalAgentConfigImportHistory.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::v2::{ExternalAgentConfigImportItemTypeFailure, ExternalAgentConfigImportItemTypeSuccess};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ExternalAgentConfigImportHistory {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub import_id: String,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub provider_id: Option<String>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub completed_at_ms: i64,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub successes: Vec<ExternalAgentConfigImportItemTypeSuccess>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub failures: Vec<ExternalAgentConfigImportItemTypeFailure>,
}
