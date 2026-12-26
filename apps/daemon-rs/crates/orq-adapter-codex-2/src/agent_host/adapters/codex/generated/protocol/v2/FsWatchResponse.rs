//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/FsWatchResponse.ts
use serde::{Deserialize, Serialize};
use orq_adapter_codex_1::agent_host::adapters::codex::generated::protocol::AbsolutePathBuf;

/// Successful response for `fs/watch`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct FsWatchResponse {
    /// Canonicalized path associated with the watch.
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub path: AbsolutePathBuf,
}
