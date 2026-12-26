//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/SendAddCreditsNudgeEmailResponse.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::v2::AddCreditsNudgeEmailStatus;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SendAddCreditsNudgeEmailResponse {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub status: AddCreditsNudgeEmailStatus,
}
