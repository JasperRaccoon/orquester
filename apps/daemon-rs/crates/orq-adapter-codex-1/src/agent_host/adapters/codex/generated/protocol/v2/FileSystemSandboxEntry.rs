//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/FileSystemSandboxEntry.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::v2::{FileSystemAccessMode, FileSystemPath};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct FileSystemSandboxEntry {
    pub path: FileSystemPath,
    pub access: FileSystemAccessMode,
}
