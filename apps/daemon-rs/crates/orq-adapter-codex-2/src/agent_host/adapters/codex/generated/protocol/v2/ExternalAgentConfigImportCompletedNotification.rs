//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ExternalAgentConfigImportCompletedNotification.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::v2::ExternalAgentConfigImportTypeResult;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ExternalAgentConfigImportCompletedNotification {
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub import_id: String,
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub item_type_results: Vec<ExternalAgentConfigImportTypeResult>,
}
