//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/NewThreadModelDefaults.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::ReasoningEffort;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct NewThreadModelDefaults {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub model: Option<String>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub model_reasoning_effort: Option<ReasoningEffort>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub service_tier: Option<String>,
}
