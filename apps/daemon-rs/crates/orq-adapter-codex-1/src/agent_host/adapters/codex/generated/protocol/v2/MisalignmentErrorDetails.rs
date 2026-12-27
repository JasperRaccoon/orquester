//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/MisalignmentErrorDetails.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::v2::MisalignmentSteer;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct MisalignmentErrorDetails {
    /// Open-ended classification; clients must accept categories added by Responses.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub error_type: Option<String>,
    /// A substantive localized explanation is required before offering continuation.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub detailed_explanation: Option<String>,
    /// Instruction to submit as the next turn's user input if continuation is confirmed.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub steer: Option<MisalignmentSteer>,
}
