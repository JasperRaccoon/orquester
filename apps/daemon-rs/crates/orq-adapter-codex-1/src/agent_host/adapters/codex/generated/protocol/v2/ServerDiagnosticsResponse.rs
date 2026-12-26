//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ServerDiagnosticsResponse.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::v2::{ServerDiagnosticsGauge, ServerDiagnosticsProcess};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ServerDiagnosticsResponse {
    pub process: ServerDiagnosticsProcess,
    pub gauges: Vec<ServerDiagnosticsGauge>,
}
