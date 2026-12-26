//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ThreadGoal.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::v2::ThreadGoalStatus;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ThreadGoal {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub thread_id: String,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub objective: String,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub status: ThreadGoalStatus,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub token_budget: Option<i64>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub tokens_used: i64,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub time_used_seconds: i64,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub created_at: i64,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub updated_at: i64,
}
