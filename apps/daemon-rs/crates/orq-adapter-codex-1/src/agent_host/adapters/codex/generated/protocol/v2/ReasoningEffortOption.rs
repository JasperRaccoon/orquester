//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ReasoningEffortOption.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::ReasoningEffort;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ReasoningEffortOption {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub reasoning_effort: ReasoningEffort,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub description: String,
}
