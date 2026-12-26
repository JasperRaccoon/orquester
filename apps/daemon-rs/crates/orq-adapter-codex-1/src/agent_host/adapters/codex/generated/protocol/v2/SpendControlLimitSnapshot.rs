//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/SpendControlLimitSnapshot.ts
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SpendControlLimitSnapshot {
    pub limit: String,
    pub used: String,
    pub remaining_percent: f64,
    pub resets_at: i64,
}
