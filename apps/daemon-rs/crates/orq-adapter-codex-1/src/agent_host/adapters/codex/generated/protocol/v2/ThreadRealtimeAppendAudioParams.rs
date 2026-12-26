//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ThreadRealtimeAppendAudioParams.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::v2::ThreadRealtimeAudioChunk;

/// EXPERIMENTAL - append audio input to thread realtime.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ThreadRealtimeAppendAudioParams {
    pub thread_id: String,
    pub audio: ThreadRealtimeAudioChunk,
}
