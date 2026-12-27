//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/TextRange.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::v2::TextPosition;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TextRange {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub start: TextPosition,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub end: TextPosition,
}
