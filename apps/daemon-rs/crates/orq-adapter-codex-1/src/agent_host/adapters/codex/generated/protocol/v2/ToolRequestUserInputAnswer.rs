//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ToolRequestUserInputAnswer.ts
use serde::{Deserialize, Serialize};

/// EXPERIMENTAL. Captures a user's answer to a request_user_input question.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ToolRequestUserInputAnswer {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub answers: Vec<String>,
}
