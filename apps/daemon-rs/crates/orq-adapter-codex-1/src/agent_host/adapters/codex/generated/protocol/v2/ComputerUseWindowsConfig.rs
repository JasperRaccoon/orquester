//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ComputerUseWindowsConfig.ts
use serde::{Deserialize, Serialize};
use indexmap::IndexMap;
use crate::agent_host::adapters::codex::generated::protocol::v2::{AllowDenyRequirement, ComputerUseWindowsExeConfig};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ComputerUseWindowsConfig {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub aumids: Option<IndexMap<String, AllowDenyRequirement>>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub exes: Option<Vec<ComputerUseWindowsExeConfig>>,
}
