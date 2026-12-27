//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/SubagentMigration.ts
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SubagentMigration {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub name: String,
}
