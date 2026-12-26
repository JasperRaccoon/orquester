//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ComputerUseWindowsExeConfig.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::v2::AllowDenyRequirement;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ComputerUseWindowsExeConfig {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub publisher_name: String,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub product_name: String,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub binary_name: Option<String>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub access: AllowDenyRequirement,
}
