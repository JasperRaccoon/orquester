//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ThreadUsageBreakdownGroup.ts
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ThreadUsageBreakdownGroup {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub model: Option<String>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub reasoning_effort: Option<String>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub speed: Option<String>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub estimated_usage_credits_micros: i64,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub net_new_input_tokens: Option<i64>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub cached_input_tokens: Option<i64>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub input_tokens: Option<i64>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub output_tokens: Option<i64>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub total_tokens: Option<i64>,
}
