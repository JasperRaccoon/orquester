//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/SkillErrorInfo.ts
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SkillErrorInfo {
    pub path: String,
    pub message: String,
}
