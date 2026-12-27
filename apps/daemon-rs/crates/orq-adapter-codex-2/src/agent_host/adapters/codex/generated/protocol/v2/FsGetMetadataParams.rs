//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/FsGetMetadataParams.ts
use serde::{Deserialize, Serialize};
use orq_adapter_codex_1::agent_host::adapters::codex::generated::protocol::AbsolutePathBuf;

/// Request metadata for an absolute path.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct FsGetMetadataParams {
    /// Absolute path to inspect.
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub path: AbsolutePathBuf,
}
