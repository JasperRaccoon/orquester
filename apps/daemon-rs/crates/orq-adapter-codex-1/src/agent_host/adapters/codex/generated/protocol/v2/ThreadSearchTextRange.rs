//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ThreadSearchTextRange.ts
use serde::{Deserialize, Serialize};

/// UTF-16 code-unit range within `snippet`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ThreadSearchTextRange {
    /// Inclusive UTF-16 code-unit offset.
    pub start: i64,
    /// Exclusive UTF-16 code-unit offset.
    pub end: i64,
}
