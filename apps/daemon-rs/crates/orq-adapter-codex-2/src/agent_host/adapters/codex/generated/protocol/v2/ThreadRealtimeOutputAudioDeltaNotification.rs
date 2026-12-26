//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ThreadRealtimeOutputAudioDeltaNotification.ts
use serde::{Deserialize, Serialize};
use orq_adapter_codex_1::agent_host::adapters::codex::generated::protocol::v2::ThreadRealtimeAudioChunk;

/// EXPERIMENTAL - streamed output audio emitted by thread realtime.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ThreadRealtimeOutputAudioDeltaNotification {
    pub thread_id: String,
    pub audio: ThreadRealtimeAudioChunk,
}
