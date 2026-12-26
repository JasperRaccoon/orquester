//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/SkillsListParams.ts
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SkillsListParams {
    /// When empty, defaults to the current session working directory.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cwds: Option<Vec<String>>,
    /// When true, bypass the skills cache and re-scan skills from disk.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub force_reload: Option<bool>,
}
