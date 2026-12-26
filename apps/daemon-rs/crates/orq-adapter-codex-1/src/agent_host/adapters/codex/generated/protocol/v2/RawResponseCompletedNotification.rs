//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/RawResponseCompletedNotification.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::v2::{ResponseUsageMetadata, TokenUsageBreakdown};

/// Internal-only notification containing the exact usage from one upstream
/// Responses API completion.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct RawResponseCompletedNotification {
    pub thread_id: String,
    pub turn_id: String,
    pub response_id: String,
    pub usage: Option<TokenUsageBreakdown>,
    pub usage_metadata: Option<ResponseUsageMetadata>,
}
