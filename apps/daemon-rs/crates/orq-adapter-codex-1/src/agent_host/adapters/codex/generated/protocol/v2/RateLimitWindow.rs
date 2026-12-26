//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/RateLimitWindow.ts
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct RateLimitWindow {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub used_percent: f64,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub window_duration_mins: Option<i64>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub resets_at: Option<i64>,
}
