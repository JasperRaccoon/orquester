//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/FsReadDirectoryResponse.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::v2::FsReadDirectoryEntry;

/// Directory entries returned by `fs/readDirectory`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct FsReadDirectoryResponse {
    /// Direct child entries in the requested directory.
    pub entries: Vec<FsReadDirectoryEntry>,
}
