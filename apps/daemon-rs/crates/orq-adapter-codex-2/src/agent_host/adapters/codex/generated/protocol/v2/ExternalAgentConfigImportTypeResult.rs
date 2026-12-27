//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ExternalAgentConfigImportTypeResult.ts
use serde::{Deserialize, Serialize};
use orq_adapter_codex_1::agent_host::adapters::codex::generated::protocol::v2::{ExternalAgentConfigImportItemTypeFailure, ExternalAgentConfigImportItemTypeSuccess, ExternalAgentConfigMigrationItemType};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ExternalAgentConfigImportTypeResult {
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub item_type: ExternalAgentConfigMigrationItemType,
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub successes: Vec<ExternalAgentConfigImportItemTypeSuccess>,
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub failures: Vec<ExternalAgentConfigImportItemTypeFailure>,
}
