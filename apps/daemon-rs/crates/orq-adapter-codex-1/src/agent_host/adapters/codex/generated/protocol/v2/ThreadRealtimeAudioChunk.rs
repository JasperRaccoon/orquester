//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ThreadRealtimeAudioChunk.ts
use serde::{Deserialize, Serialize};

/// EXPERIMENTAL - thread realtime audio chunk.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ThreadRealtimeAudioChunk {
    pub data: String,
    pub sample_rate: i64,
    pub num_channels: i64,
    pub samples_per_channel: Option<i64>,
    pub item_id: Option<String>,
}
