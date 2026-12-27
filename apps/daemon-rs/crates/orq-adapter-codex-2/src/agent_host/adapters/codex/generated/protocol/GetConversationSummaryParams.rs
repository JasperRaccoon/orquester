//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/GetConversationSummaryParams.ts
use serde::{Deserialize, Serialize};
use ::serde_json::Value;
use orq_adapter_codex_1::agent_host::adapters::codex::generated::protocol::ThreadId;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum GetConversationSummaryParams {
    #[serde(rename = "rolloutPath")]
    RolloutPath(String),
    #[serde(rename = "conversationId")]
    ConversationId(ThreadId),
    /// A value this build does not know, as it came.
    #[serde(untagged)]
    Unrecognized(Value),
}
impl Default for GetConversationSummaryParams {
    fn default() -> Self {
        Self::Unrecognized(Value::Null)
    }
}
