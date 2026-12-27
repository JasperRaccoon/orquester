//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/AccountTokenUsageDailyBucket.ts
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AccountTokenUsageDailyBucket {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub start_date: String,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub tokens: i64,
}
