//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ThreadEnvironment.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::LegacyAppPathString;

/// An environment selected by a loaded thread, independent of connection status.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ThreadEnvironment {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub environment_id: String,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub cwd: LegacyAppPathString,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub runtime_workspace_roots: Vec<LegacyAppPathString>,
}
