//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ByteRange.ts
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ByteRange {
    pub start: i64,
    pub end: i64,
}
