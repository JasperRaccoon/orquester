//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/ExecCommandApprovalResponse.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::ReviewDecision;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ExecCommandApprovalResponse {
    pub decision: ReviewDecision,
}
