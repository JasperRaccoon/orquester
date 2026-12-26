//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/SkillSummary.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::AbsolutePathBuf;
use crate::agent_host::adapters::codex::generated::protocol::v2::SkillInterface;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SkillSummary {
    pub name: String,
    pub description: String,
    pub short_description: Option<String>,
    pub interface: Option<SkillInterface>,
    pub path: Option<AbsolutePathBuf>,
    pub enabled: bool,
}
