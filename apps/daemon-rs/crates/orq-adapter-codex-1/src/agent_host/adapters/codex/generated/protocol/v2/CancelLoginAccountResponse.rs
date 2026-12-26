//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/CancelLoginAccountResponse.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::v2::CancelLoginAccountStatus;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CancelLoginAccountResponse {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub status: CancelLoginAccountStatus,
}
