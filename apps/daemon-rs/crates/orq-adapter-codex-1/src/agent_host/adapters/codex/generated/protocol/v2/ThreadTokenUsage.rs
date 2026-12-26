//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ThreadTokenUsage.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::v2::TokenUsageBreakdown;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ThreadTokenUsage {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub total: TokenUsageBreakdown,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub last: TokenUsageBreakdown,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub model_context_window: Option<i64>,
}
