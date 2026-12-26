//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ComputerUseWindowsRequirements.ts
use serde::{Deserialize, Serialize};
use indexmap::IndexMap;
use crate::agent_host::adapters::codex::generated::protocol::v2::{AllowDenyRequirement, ComputerUseWindowsExeRequirement};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ComputerUseWindowsRequirements {
    pub aumids: Option<IndexMap<String, AllowDenyRequirement>>,
    pub exes: Option<Vec<ComputerUseWindowsExeRequirement>>,
}
