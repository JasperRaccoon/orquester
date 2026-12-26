//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/RealtimeVoicesList.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::RealtimeVoice;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct RealtimeVoicesList {
    pub v1: Vec<RealtimeVoice>,
    pub v2: Vec<RealtimeVoice>,
    pub default_v1: RealtimeVoice,
    pub default_v2: RealtimeVoice,
}
