//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/MemoryCitationEntry.ts
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct MemoryCitationEntry {
    pub path: String,
    pub line_start: i64,
    pub line_end: i64,
    pub note: String,
}
