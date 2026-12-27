//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ByteRange.ts
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ByteRange {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub start: i64,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub end: i64,
}
