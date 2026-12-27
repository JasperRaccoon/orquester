//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/FsCreateDirectoryParams.ts
use serde::{Deserialize, Serialize};
use orq_adapter_codex_1::agent_host::adapters::codex::generated::protocol::AbsolutePathBuf;

/// Create a directory on the host filesystem.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct FsCreateDirectoryParams {
    /// Absolute directory path to create.
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub path: AbsolutePathBuf,
    /// Whether parent directories should also be created. Defaults to `true`.
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub recursive: Option<Option<bool>>,
}
