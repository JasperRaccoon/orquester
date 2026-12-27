//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ProcessResizePtyParams.ts
use serde::{Deserialize, Serialize};
use orq_adapter_codex_1::agent_host::adapters::codex::generated::protocol::v2::ProcessTerminalSize;

/// Resize a running PTY-backed `process/spawn` session.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ProcessResizePtyParams {
    /// Client-supplied, connection-scoped `processHandle` from `process/spawn`.
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub process_handle: String,
    /// New PTY size in character cells.
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub size: ProcessTerminalSize,
}
