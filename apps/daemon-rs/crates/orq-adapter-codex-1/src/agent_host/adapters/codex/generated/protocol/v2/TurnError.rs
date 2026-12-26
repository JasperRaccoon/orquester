//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/TurnError.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::v2::{CodexErrorInfo, MisalignmentErrorDetails};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct TurnError {
    pub message: String,
    pub codex_error_info: Option<CodexErrorInfo>,
    pub additional_details: Option<String>,
    /// Optional public explanation and continuation instruction for a misalignment block.
    pub misalignment: Option<MisalignmentErrorDetails>,
}
