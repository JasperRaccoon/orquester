//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ExternalAgentDetectedConnectorCandidate.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::v2::ExternalAgentDetectedConnectorSource;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ExternalAgentDetectedConnectorCandidate {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub name: String,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub session_count: i64,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub source: ExternalAgentDetectedConnectorSource,
}
