//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ThreadTokenUsageUpdatedNotification.ts
use serde::{Deserialize, Serialize};
use orq_adapter_codex_1::agent_host::adapters::codex::generated::protocol::v2::ThreadTokenUsage;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ThreadTokenUsageUpdatedNotification {
    pub thread_id: String,
    pub turn_id: String,
    pub token_usage: ThreadTokenUsage,
}
