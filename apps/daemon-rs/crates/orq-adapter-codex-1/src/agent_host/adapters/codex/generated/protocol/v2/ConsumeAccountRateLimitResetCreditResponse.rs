//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ConsumeAccountRateLimitResetCreditResponse.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::v2::ConsumeAccountRateLimitResetCreditOutcome;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ConsumeAccountRateLimitResetCreditResponse {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub outcome: ConsumeAccountRateLimitResetCreditOutcome,
}
