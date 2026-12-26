//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ThreadRealtimeTranscriptDoneNotification.ts
use serde::{Deserialize, Serialize};

/// EXPERIMENTAL - final transcript text emitted when realtime completes
/// a transcript part.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ThreadRealtimeTranscriptDoneNotification {
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub thread_id: String,
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub role: String,
    /// Final complete text for the transcript part.
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub text: String,
}
