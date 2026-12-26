//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ThreadUsage.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::v2::ThreadUsageBreakdownGroup;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ThreadUsage {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub thread_id: String,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub estimated_usage_credits_micros: i64,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub estimated_usage_usd_micros: Option<i64>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub groups: Vec<ThreadUsageBreakdownGroup>,
}
