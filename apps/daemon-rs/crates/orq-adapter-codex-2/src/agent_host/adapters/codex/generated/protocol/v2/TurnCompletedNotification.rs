//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/TurnCompletedNotification.ts
use serde::{Deserialize, Serialize};
use orq_adapter_codex_1::agent_host::adapters::codex::generated::protocol::v2::Turn;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct TurnCompletedNotification {
    pub thread_id: String,
    pub turn: Turn,
}
