//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/LocalShellExecAction.ts
use serde::{Deserialize, Serialize};
use indexmap::IndexMap;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LocalShellExecAction {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub command: Vec<String>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub timeout_ms: Option<i64>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub working_directory: Option<String>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub env: Option<IndexMap<String, String>>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub user: Option<String>,
}
