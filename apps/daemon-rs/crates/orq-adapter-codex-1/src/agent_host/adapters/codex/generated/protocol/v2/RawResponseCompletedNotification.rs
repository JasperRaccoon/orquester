//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/RawResponseCompletedNotification.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::v2::{ResponseUsageMetadata, TokenUsageBreakdown};

/// Internal-only notification containing the exact usage from one upstream
/// Responses API completion.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct RawResponseCompletedNotification {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub thread_id: String,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub turn_id: String,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub response_id: String,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub usage: Option<TokenUsageBreakdown>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub usage_metadata: Option<ResponseUsageMetadata>,
}
