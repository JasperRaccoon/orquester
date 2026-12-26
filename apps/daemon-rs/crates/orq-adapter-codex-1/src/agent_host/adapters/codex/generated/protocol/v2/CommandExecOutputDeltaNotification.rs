//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/CommandExecOutputDeltaNotification.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::v2::CommandExecOutputStream;

/// Base64-encoded output chunk emitted for a streaming `command/exec` request.
///
/// These notifications are connection-scoped. If the originating connection
/// closes, the server terminates the process.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CommandExecOutputDeltaNotification {
    /// Client-supplied, connection-scoped `processId` from the original
    /// `command/exec` request.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub process_id: String,
    /// Output stream for this chunk.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub stream: CommandExecOutputStream,
    /// Base64-encoded output bytes.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub delta_base64: String,
    /// `true` on the final streamed chunk for a stream when `outputBytesCap`
    /// truncated later output on that stream.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub cap_reached: bool,
}
