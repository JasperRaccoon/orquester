//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/CommandExecResponse.ts
use serde::{Deserialize, Serialize};

/// Final buffered result for `command/exec`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CommandExecResponse {
    /// Process exit code.
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub exit_code: i64,
    /// Buffered stdout capture.
    ///
    /// Empty when stdout was streamed via `command/exec/outputDelta`.
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub stdout: String,
    /// Buffered stderr capture.
    ///
    /// Empty when stderr was streamed via `command/exec/outputDelta`.
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub stderr: String,
}
