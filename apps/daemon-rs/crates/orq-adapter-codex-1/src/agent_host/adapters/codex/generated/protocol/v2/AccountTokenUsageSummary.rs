//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/AccountTokenUsageSummary.ts
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AccountTokenUsageSummary {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub lifetime_tokens: Option<i64>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub peak_daily_tokens: Option<i64>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub longest_running_turn_sec: Option<i64>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub current_streak_days: Option<i64>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub longest_streak_days: Option<i64>,
}
