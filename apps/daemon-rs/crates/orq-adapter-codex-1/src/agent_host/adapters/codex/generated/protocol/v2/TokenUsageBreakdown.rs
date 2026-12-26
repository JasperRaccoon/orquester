//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/TokenUsageBreakdown.ts
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct TokenUsageBreakdown {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub total_tokens: i64,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub input_tokens: i64,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub cached_input_tokens: i64,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub cache_write_input_tokens: i64,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub output_tokens: i64,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub reasoning_output_tokens: i64,
}
