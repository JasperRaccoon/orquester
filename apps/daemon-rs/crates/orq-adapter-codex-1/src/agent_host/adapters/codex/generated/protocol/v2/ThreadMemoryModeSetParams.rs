//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ThreadMemoryModeSetParams.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::ThreadMemoryMode;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ThreadMemoryModeSetParams {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub thread_id: String,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub mode: ThreadMemoryMode,
}
