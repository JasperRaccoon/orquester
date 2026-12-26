//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/UserVerificationVerifyResponse.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::v2::UserVerificationProof;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct UserVerificationVerifyResponse {
    pub proof: UserVerificationProof,
}
