//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ComputerUseMacosConfig.ts
use serde::{Deserialize, Serialize};
use indexmap::IndexMap;
use crate::agent_host::adapters::codex::generated::protocol::v2::AllowDenyRequirement;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ComputerUseMacosConfig {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub bundle_ids: Option<IndexMap<String, AllowDenyRequirement>>,
}
