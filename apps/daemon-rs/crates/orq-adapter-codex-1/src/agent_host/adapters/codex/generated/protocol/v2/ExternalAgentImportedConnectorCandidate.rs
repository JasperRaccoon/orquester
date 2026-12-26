//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ExternalAgentImportedConnectorCandidate.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::v2::ExternalAgentImportedConnectorSource;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ExternalAgentImportedConnectorCandidate {
    pub name: String,
    pub session_count: i64,
    pub source: ExternalAgentImportedConnectorSource,
}
