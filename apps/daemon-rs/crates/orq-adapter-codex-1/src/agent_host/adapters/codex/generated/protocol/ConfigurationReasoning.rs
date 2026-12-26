//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/ConfigurationReasoning.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::ReasoningEffort;

/// Reasoning settings interpreted by the backend for the routed model.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ConfigurationReasoning {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub effort: ReasoningEffort,
}
