//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/GetWorkspaceMessagesResponse.ts
use serde::{Deserialize, Serialize};
use orq_adapter_codex_1::agent_host::adapters::codex::generated::protocol::v2::WorkspaceMessage;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct GetWorkspaceMessagesResponse {
    /// Whether the workspace-message backend route is available for this client.
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub feature_enabled: bool,
    /// Active workspace messages returned by the backend.
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub messages: Vec<WorkspaceMessage>,
}
