//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ThreadRealtimeAppendTextParams.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::ConversationTextRole;

/// EXPERIMENTAL - append text input to thread realtime.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ThreadRealtimeAppendTextParams {
    pub thread_id: String,
    pub text: String,
    pub role: ConversationTextRole,
}
