//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ThreadRealtimeStopParams.ts
use serde::{Deserialize, Serialize};

/// EXPERIMENTAL - stop thread realtime.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ThreadRealtimeStopParams {
    pub thread_id: String,
}
