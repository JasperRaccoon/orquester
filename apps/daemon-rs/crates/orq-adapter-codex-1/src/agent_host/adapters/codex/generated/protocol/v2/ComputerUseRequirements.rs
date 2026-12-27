//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ComputerUseRequirements.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::v2::{AllowDenyRequirement, ComputerUseMacosRequirements, ComputerUseWindowsRequirements};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ComputerUseRequirements {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub allow_locked_computer_use: Option<bool>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub allow_persistent_approval: Option<bool>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub default_app_access: Option<AllowDenyRequirement>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub macos: Option<ComputerUseMacosRequirements>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub windows: Option<ComputerUseWindowsRequirements>,
}
