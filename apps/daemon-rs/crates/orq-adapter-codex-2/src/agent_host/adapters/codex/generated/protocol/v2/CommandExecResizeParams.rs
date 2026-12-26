//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/CommandExecResizeParams.ts
use serde::{Deserialize, Serialize};
use orq_adapter_codex_1::agent_host::adapters::codex::generated::protocol::v2::CommandExecTerminalSize;

/// Resize a running PTY-backed `command/exec` session.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CommandExecResizeParams {
    /// Client-supplied, connection-scoped `processId` from the original
    /// `command/exec` request.
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub process_id: String,
    /// New PTY size in character cells.
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub size: CommandExecTerminalSize,
}
