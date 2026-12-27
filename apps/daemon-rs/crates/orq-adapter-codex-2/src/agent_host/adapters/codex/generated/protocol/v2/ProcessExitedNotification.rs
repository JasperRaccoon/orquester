//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ProcessExitedNotification.ts
use serde::{Deserialize, Serialize};

/// Final process exit notification for `process/spawn`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ProcessExitedNotification {
    /// Client-supplied, connection-scoped `processHandle` from `process/spawn`.
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub process_handle: String,
    /// Process exit code.
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub exit_code: i64,
    /// Buffered stdout capture.
    ///
    /// Empty when stdout was streamed via `process/outputDelta`.
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub stdout: String,
    /// Whether stdout reached `outputBytesCap`.
    ///
    /// In streaming mode, stdout is empty and cap state is also reported on the
    /// final stdout `process/outputDelta` notification.
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub stdout_cap_reached: bool,
    /// Buffered stderr capture.
    ///
    /// Empty when stderr was streamed via `process/outputDelta`.
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub stderr: String,
    /// Whether stderr reached `outputBytesCap`.
    ///
    /// In streaming mode, stderr is empty and cap state is also reported on the
    /// final stderr `process/outputDelta` notification.
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub stderr_cap_reached: bool,
}
