//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ThreadRealtimeAudioChunk.ts
use serde::{Deserialize, Serialize};

/// EXPERIMENTAL - thread realtime audio chunk.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ThreadRealtimeAudioChunk {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub data: String,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub sample_rate: i64,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub num_channels: i64,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub samples_per_channel: Option<i64>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub item_id: Option<String>,
}
