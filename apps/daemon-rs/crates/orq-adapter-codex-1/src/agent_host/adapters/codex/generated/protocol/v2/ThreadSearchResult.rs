//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ThreadSearchResult.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::v2::Thread;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ThreadSearchResult {
    pub thread: Thread,
    pub snippet: String,
}
