//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ToolRequestUserInputOption.ts
use serde::{Deserialize, Serialize};

/// EXPERIMENTAL. Defines a single selectable option for request_user_input.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ToolRequestUserInputOption {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub label: String,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub description: String,
}
