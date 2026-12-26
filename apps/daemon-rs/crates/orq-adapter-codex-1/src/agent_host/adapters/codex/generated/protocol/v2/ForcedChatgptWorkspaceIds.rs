//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ForcedChatgptWorkspaceIds.ts
use serde::{Deserialize, Serialize};

/// Backward-compatible API shape for ChatGPT workspace login restrictions.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ForcedChatgptWorkspaceIds {
    String(String),
    Array(Vec<String>),
}
impl Default for ForcedChatgptWorkspaceIds {
    fn default() -> Self {
        Self::String(String::new())
    }
}
