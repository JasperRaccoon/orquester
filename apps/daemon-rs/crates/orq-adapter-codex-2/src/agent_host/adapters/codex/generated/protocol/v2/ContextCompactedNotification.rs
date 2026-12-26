//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ContextCompactedNotification.ts
use serde::{Deserialize, Serialize};

/// Deprecated: Use `ContextCompaction` item type instead.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ContextCompactedNotification {
    pub thread_id: String,
    pub turn_id: String,
}
