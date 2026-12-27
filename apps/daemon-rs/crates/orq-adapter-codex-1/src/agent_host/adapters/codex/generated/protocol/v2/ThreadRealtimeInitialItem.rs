//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ThreadRealtimeInitialItem.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::ConversationTextRole;

/// EXPERIMENTAL - role-bearing text item included when a realtime V3 session starts.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ThreadRealtimeInitialItem {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub role: ConversationTextRole,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub text: String,
}
