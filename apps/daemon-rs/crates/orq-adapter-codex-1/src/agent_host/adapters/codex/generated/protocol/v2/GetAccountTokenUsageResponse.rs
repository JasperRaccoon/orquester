//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/GetAccountTokenUsageResponse.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::v2::{AccountTokenUsageDailyBucket, AccountTokenUsageSummary, ThreadUsage};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct GetAccountTokenUsageResponse {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub summary: AccountTokenUsageSummary,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub daily_usage_buckets: Option<Vec<AccountTokenUsageDailyBucket>>,
    /// Estimated usage when a thread was requested and its billing route is available.
    #[serde(deserialize_with = "crate::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub thread_usage: Option<Option<ThreadUsage>>,
}
