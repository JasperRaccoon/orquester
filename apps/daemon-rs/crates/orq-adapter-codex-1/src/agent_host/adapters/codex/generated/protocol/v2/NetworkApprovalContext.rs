//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/NetworkApprovalContext.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::v2::NetworkApprovalProtocol;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct NetworkApprovalContext {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub host: String,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub protocol: NetworkApprovalProtocol,
}
