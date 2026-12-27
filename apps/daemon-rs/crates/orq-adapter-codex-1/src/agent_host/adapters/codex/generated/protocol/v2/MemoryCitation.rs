//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/MemoryCitation.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::v2::MemoryCitationEntry;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct MemoryCitation {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub entries: Vec<MemoryCitationEntry>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub thread_ids: Vec<String>,
}
