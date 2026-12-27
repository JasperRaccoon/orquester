//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ExternalAgentConfigImportHistoriesReadResponse.ts
use serde::{Deserialize, Serialize};
use orq_adapter_codex_1::agent_host::adapters::codex::generated::protocol::v2::{ExternalAgentConfigImportHistory, ExternalAgentImportedConnectorCandidate};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ExternalAgentConfigImportHistoriesReadResponse {
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub data: Vec<ExternalAgentConfigImportHistory>,
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub connectors: Vec<ExternalAgentImportedConnectorCandidate>,
}
