//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ExternalAgentDetectedConnectorCandidate.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::v2::ExternalAgentDetectedConnectorSource;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ExternalAgentDetectedConnectorCandidate {
    pub name: String,
    pub session_count: i64,
    pub source: ExternalAgentDetectedConnectorSource,
}
