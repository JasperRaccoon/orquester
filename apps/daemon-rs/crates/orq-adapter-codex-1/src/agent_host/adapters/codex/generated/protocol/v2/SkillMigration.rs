//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/SkillMigration.ts
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SkillMigration {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub name: String,
}
