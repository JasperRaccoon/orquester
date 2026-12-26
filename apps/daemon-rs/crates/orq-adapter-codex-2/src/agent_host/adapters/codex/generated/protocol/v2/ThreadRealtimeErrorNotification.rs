//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ThreadRealtimeErrorNotification.ts
use serde::{Deserialize, Serialize};

/// EXPERIMENTAL - emitted when thread realtime encounters an error.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ThreadRealtimeErrorNotification {
    pub thread_id: String,
    pub message: String,
}
