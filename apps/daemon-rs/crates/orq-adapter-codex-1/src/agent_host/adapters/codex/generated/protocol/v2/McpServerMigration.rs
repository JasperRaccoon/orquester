//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/McpServerMigration.ts
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct McpServerMigration {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub name: String,
}
