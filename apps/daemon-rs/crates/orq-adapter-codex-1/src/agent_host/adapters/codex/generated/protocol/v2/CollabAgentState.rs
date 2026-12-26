//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/CollabAgentState.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::v2::CollabAgentStatus;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CollabAgentState {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub status: CollabAgentStatus,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub message: Option<String>,
}
