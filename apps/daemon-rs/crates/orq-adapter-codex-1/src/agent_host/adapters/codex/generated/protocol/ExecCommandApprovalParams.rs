//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/ExecCommandApprovalParams.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::{ParsedCommand, ThreadId};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ExecCommandApprovalParams {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub conversation_id: ThreadId,
    /// Use to correlate this with [codex_protocol::protocol::ExecCommandBeginEvent]
    /// and [codex_protocol::protocol::ExecCommandEndEvent].
    #[serde(deserialize_with = "crate::lenient::field")]
    pub call_id: String,
    /// Identifier for this specific approval callback.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub approval_id: Option<String>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub command: Vec<String>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub cwd: String,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub reason: Option<String>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub parsed_cmd: Vec<ParsedCommand>,
}
