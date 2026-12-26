//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/FsWriteFileParams.ts
use serde::{Deserialize, Serialize};
use orq_adapter_codex_1::agent_host::adapters::codex::generated::protocol::AbsolutePathBuf;

/// Write a file on the host filesystem.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct FsWriteFileParams {
    /// Absolute path to write.
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub path: AbsolutePathBuf,
    /// File contents encoded as base64.
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub data_base64: String,
}
