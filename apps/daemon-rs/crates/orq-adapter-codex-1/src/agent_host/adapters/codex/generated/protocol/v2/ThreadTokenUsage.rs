//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ThreadTokenUsage.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::v2::TokenUsageBreakdown;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ThreadTokenUsage {
    pub total: TokenUsageBreakdown,
    pub last: TokenUsageBreakdown,
    pub model_context_window: Option<i64>,
}
