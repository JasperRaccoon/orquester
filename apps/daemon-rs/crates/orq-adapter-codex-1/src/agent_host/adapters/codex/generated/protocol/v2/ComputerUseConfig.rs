//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ComputerUseConfig.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::v2::{AllowDenyRequirement, ComputerUseMacosConfig, ComputerUseWindowsConfig};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ComputerUseConfig {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub default_app_access: Option<AllowDenyRequirement>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub macos: Option<ComputerUseMacosConfig>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub windows: Option<ComputerUseWindowsConfig>,
}
