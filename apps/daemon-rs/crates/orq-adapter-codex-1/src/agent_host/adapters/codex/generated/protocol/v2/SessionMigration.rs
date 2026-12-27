//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/SessionMigration.ts
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SessionMigration {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub path: String,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub cwd: String,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub title: Option<String>,
}
