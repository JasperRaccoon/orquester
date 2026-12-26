//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ThreadRealtimeListVoicesResponse.ts
use serde::{Deserialize, Serialize};
use orq_adapter_codex_1::agent_host::adapters::codex::generated::protocol::RealtimeVoicesList;

/// EXPERIMENTAL - response for listing supported realtime voices.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ThreadRealtimeListVoicesResponse {
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub voices: RealtimeVoicesList,
}
