//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/FsCopyParams.ts
use serde::{Deserialize, Serialize};
use orq_adapter_codex_1::agent_host::adapters::codex::generated::protocol::AbsolutePathBuf;

/// Copy a file or directory tree on the host filesystem.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct FsCopyParams {
    /// Absolute source path.
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub source_path: AbsolutePathBuf,
    /// Absolute destination path.
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub destination_path: AbsolutePathBuf,
    /// Required for directory copies; ignored for file copies.
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field", skip_serializing_if = "Option::is_none")]
    pub recursive: Option<bool>,
}
