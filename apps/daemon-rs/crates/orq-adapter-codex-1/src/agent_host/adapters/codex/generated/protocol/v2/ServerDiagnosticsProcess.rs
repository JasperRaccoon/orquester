//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ServerDiagnosticsProcess.ts
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ServerDiagnosticsProcess {
    pub id: i64,
    pub resident_memory_bytes: Option<i64>,
    pub physical_footprint_bytes: Option<i64>,
}
