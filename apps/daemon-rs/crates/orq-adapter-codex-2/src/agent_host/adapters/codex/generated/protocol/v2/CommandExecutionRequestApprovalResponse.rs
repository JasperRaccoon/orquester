//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/CommandExecutionRequestApprovalResponse.ts
use serde::{Deserialize, Serialize};
use orq_adapter_codex_1::agent_host::adapters::codex::generated::protocol::v2::CommandExecutionApprovalDecision;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CommandExecutionRequestApprovalResponse {
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub decision: CommandExecutionApprovalDecision,
}
