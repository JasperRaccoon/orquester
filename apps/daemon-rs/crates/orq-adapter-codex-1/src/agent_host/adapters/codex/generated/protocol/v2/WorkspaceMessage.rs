//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/WorkspaceMessage.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::v2::WorkspaceMessageType;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct WorkspaceMessage {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub message_id: String,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub message_type: WorkspaceMessageType,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub message_body: String,
    /// Unix timestamp (in seconds) when the message was created.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub created_at: Option<i64>,
    /// Unix timestamp (in seconds) when the message was archived.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub archived_at: Option<i64>,
}
