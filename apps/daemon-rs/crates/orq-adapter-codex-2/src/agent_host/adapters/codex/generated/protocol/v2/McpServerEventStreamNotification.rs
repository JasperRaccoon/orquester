//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/McpServerEventStreamNotification.ts
use serde::{Deserialize, Serialize};
use orq_adapter_codex_1::agent_host::adapters::codex::generated::protocol::v2::McpServerEventNotification;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct McpServerEventStreamNotification {
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub subscription_id: String,
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub notification: McpServerEventNotification,
}
