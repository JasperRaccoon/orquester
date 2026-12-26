//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ComputerUseMacosRequirements.ts
use serde::{Deserialize, Serialize};
use indexmap::IndexMap;
use crate::agent_host::adapters::codex::generated::protocol::v2::AllowDenyRequirement;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ComputerUseMacosRequirements {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub bundle_ids: Option<IndexMap<String, AllowDenyRequirement>>,
}
