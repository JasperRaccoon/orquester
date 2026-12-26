//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/SleepItem.ts
use serde::{Deserialize, Serialize};

/// Display item emitted by the interruptible `clock.sleep` tool.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SleepItem {
    pub id: String,
    pub duration_ms: i64,
}
