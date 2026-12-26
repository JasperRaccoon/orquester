//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/RateLimitResetCreditsSummary.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::v2::RateLimitResetCredit;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct RateLimitResetCreditsSummary {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub available_count: i64,
    /// Detail rows for available reset credits, when the backend provides them.
    ///
    /// `null` means only `availableCount` is known, while an empty array means details were fetched
    /// and no available credits were returned. The backend may cap this list, so its length can be
    /// less than `availableCount`.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub credits: Option<Vec<RateLimitResetCredit>>,
}
