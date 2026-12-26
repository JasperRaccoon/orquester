//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/GitDiffToRemoteResponse.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::GitSha;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct GitDiffToRemoteResponse {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub sha: GitSha,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub diff: String,
}
