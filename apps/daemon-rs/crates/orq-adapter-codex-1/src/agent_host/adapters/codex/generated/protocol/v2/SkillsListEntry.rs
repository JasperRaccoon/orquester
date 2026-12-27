//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/SkillsListEntry.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::v2::{SkillErrorInfo, SkillMetadata};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SkillsListEntry {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub cwd: String,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub skills: Vec<SkillMetadata>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub errors: Vec<SkillErrorInfo>,
}
