//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ExternalAgentConfigDetectResponse.ts
use serde::{Deserialize, Serialize};
use orq_adapter_codex_1::agent_host::adapters::codex::generated::protocol::v2::{ExternalAgentConfigMigrationItem, ExternalAgentDetectedConnectorCandidate};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ExternalAgentConfigDetectResponse {
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub items: Vec<ExternalAgentConfigMigrationItem>,
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub connectors: Vec<ExternalAgentDetectedConnectorCandidate>,
}
