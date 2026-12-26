//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/McpServerStatusUpdatedNotification.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::v2::{McpServerStartupFailureReason, McpServerStartupState};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct McpServerStatusUpdatedNotification {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub thread_id: Option<String>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub name: String,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub status: McpServerStartupState,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub error: Option<String>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub failure_reason: Option<McpServerStartupFailureReason>,
}
