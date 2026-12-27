//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/FsReadFileParams.ts
use serde::{Deserialize, Serialize};
use orq_adapter_codex_1::agent_host::adapters::codex::generated::protocol::AbsolutePathBuf;

/// Read a file from the host filesystem.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct FsReadFileParams {
    /// Absolute path to read.
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub path: AbsolutePathBuf,
}
