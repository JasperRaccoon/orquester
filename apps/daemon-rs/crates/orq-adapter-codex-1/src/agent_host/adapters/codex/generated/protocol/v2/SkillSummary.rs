//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/SkillSummary.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::AbsolutePathBuf;
use crate::agent_host::adapters::codex::generated::protocol::v2::SkillInterface;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SkillSummary {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub name: String,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub description: String,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub short_description: Option<String>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub interface: Option<SkillInterface>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub path: Option<AbsolutePathBuf>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub enabled: bool,
}
