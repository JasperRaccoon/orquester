//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/MemoryCitationEntry.ts
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct MemoryCitationEntry {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub path: String,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub line_start: i64,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub line_end: i64,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub note: String,
}
