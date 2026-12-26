//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ThreadRealtimeStartedNotification.ts
use serde::{Deserialize, Serialize};
use orq_adapter_codex_1::agent_host::adapters::codex::generated::protocol::RealtimeConversationVersion;

/// EXPERIMENTAL - emitted when thread realtime startup is accepted.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ThreadRealtimeStartedNotification {
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub thread_id: String,
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub realtime_session_id: Option<String>,
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub version: RealtimeConversationVersion,
}
