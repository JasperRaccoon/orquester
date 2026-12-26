//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/SandboxWorkspaceWrite.ts
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SandboxWorkspaceWrite {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub writable_roots: Vec<String>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub network_access: bool,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub exclude_tmpdir_env_var: bool,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub exclude_slash_tmp: bool,
}
