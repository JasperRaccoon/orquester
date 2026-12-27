//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/TurnError.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::v2::{CodexErrorInfo, MisalignmentErrorDetails};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct TurnError {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub message: String,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub codex_error_info: Option<CodexErrorInfo>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub additional_details: Option<String>,
    /// Optional public explanation and continuation instruction for a misalignment block.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub misalignment: Option<MisalignmentErrorDetails>,
}
