//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ThreadRealtimeTranscriptDeltaNotification.ts
use serde::{Deserialize, Serialize};

/// EXPERIMENTAL - flat transcript delta emitted whenever realtime
/// transcript text changes.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ThreadRealtimeTranscriptDeltaNotification {
    pub thread_id: String,
    pub role: String,
    /// Live transcript delta from the realtime event.
    pub delta: String,
}
