//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ThreadRealtimeItemTranscriptDeltaNotification.ts
use serde::{Deserialize, Serialize};

/// EXPERIMENTAL - text appended to an active realtime transcript item.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ThreadRealtimeItemTranscriptDeltaNotification {
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub thread_id: String,
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub item_id: String,
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub delta: String,
}
