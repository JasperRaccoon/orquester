//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ProcessTerminalSize.ts
use serde::{Deserialize, Serialize};

/// PTY size in character cells for `process/spawn` PTY sessions.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProcessTerminalSize {
    /// Terminal height in character cells.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub rows: i64,
    /// Terminal width in character cells.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub cols: i64,
}
