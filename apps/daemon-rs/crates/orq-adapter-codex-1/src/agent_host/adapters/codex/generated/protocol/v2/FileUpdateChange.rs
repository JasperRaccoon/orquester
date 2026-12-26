//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/FileUpdateChange.ts
use serde::{Deserialize, Serialize};
use ::serde_json::Value;
use crate::agent_host::adapters::codex::generated::protocol::v2::PatchChangeKind;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct FileUpdateChange {
    pub path: String,
    pub kind: PatchChangeKind,
    pub diff: String,
    /// What this build does not know, as it came.
    #[serde(flatten)]
    pub extra: ::serde_json::Map<String, Value>,
}
