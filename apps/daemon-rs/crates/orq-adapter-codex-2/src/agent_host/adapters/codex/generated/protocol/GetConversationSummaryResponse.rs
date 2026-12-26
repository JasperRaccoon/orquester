//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/GetConversationSummaryResponse.ts
use serde::{Deserialize, Serialize};
use orq_adapter_codex_1::agent_host::adapters::codex::generated::protocol::ConversationSummary;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct GetConversationSummaryResponse {
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub summary: ConversationSummary,
}
