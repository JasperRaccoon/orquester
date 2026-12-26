//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/Settings.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::ReasoningEffort;

/// Settings for a collaboration mode.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub model: String,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub reasoning_effort: Option<ReasoningEffort>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub developer_instructions: Option<String>,
}
