//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/LocalShellExecAction.ts
use serde::{Deserialize, Serialize};
use indexmap::IndexMap;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LocalShellExecAction {
    pub command: Vec<String>,
    pub timeout_ms: Option<i64>,
    pub working_directory: Option<String>,
    pub env: Option<IndexMap<String, String>>,
    pub user: Option<String>,
}
