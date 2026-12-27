//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ProjectRoot.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::AbsolutePathBuf;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProjectRoot {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub path: AbsolutePathBuf,
}
