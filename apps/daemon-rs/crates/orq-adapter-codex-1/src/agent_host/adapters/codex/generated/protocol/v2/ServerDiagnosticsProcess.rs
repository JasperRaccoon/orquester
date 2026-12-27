//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ServerDiagnosticsProcess.ts
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ServerDiagnosticsProcess {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub id: i64,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub resident_memory_bytes: Option<i64>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub physical_footprint_bytes: Option<i64>,
}
