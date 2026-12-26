//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/SendAddCreditsNudgeEmailParams.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::v2::AddCreditsNudgeCreditType;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SendAddCreditsNudgeEmailParams {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub credit_type: AddCreditsNudgeCreditType,
}
