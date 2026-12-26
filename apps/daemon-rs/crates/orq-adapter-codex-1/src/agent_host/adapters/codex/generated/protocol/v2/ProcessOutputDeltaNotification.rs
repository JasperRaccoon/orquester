//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ProcessOutputDeltaNotification.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::v2::ProcessOutputStream;

/// Base64-encoded output chunk emitted for a streaming `process/spawn` request.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ProcessOutputDeltaNotification {
    /// Client-supplied, connection-scoped `processHandle` from `process/spawn`.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub process_handle: String,
    /// Output stream this chunk belongs to.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub stream: ProcessOutputStream,
    /// Base64-encoded output bytes.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub delta_base64: String,
    /// True on the final streamed chunk for this stream when output was
    /// truncated by `outputBytesCap`.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub cap_reached: bool,
}
