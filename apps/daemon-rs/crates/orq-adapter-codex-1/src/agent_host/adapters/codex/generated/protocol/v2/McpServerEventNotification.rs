//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/McpServerEventNotification.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::serde_json::JsonValue;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct McpServerEventNotification {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub method: String,
    pub params: JsonValue,
}
