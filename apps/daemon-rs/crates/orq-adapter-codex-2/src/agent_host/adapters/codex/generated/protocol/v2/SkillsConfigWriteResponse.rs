//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/SkillsConfigWriteResponse.ts
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SkillsConfigWriteResponse {
    pub effective_enabled: bool,
}
