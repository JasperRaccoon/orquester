//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/SpendControlLimitSnapshot.ts
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SpendControlLimitSnapshot {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub limit: String,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub used: String,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub remaining_percent: f64,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub resets_at: i64,
}
