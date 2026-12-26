//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/TextPosition.ts
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TextPosition {
    /// 1-based line number.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub line: i64,
    /// 1-based column number (in Unicode scalar values).
    #[serde(deserialize_with = "crate::lenient::field")]
    pub column: i64,
}
