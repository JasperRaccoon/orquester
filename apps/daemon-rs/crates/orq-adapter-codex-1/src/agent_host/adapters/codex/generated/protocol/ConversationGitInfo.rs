//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/ConversationGitInfo.ts
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ConversationGitInfo {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub sha: Option<String>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub branch: Option<String>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub origin_url: Option<String>,
}
