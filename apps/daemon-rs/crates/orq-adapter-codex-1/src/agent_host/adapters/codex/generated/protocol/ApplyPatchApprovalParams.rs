//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/ApplyPatchApprovalParams.ts
use serde::{Deserialize, Serialize};
use indexmap::IndexMap;
use crate::agent_host::adapters::codex::generated::protocol::{FileChange, ThreadId};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ApplyPatchApprovalParams {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub conversation_id: ThreadId,
    /// Use to correlate this with [codex_protocol::protocol::PatchApplyBeginEvent]
    /// and [codex_protocol::protocol::PatchApplyEndEvent].
    #[serde(deserialize_with = "crate::lenient::field")]
    pub call_id: String,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub file_changes: IndexMap<String, FileChange>,
    /// Optional explanatory reason (e.g. request for extra write access).
    #[serde(deserialize_with = "crate::lenient::field")]
    pub reason: Option<String>,
    /// When set, the agent is asking the user to allow writes under this root
    /// for the remainder of the session (unclear if this is honored today).
    #[serde(deserialize_with = "crate::lenient::field")]
    pub grant_root: Option<String>,
}
