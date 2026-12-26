//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/CommandExecTerminalSize.ts
use serde::{Deserialize, Serialize};

/// PTY size in character cells for `command/exec` PTY sessions.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CommandExecTerminalSize {
    /// Terminal height in character cells.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub rows: i64,
    /// Terminal width in character cells.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub cols: i64,
}
