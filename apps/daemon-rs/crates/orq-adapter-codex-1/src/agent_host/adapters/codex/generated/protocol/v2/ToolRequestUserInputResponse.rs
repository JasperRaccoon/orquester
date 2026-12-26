//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ToolRequestUserInputResponse.ts
use serde::{Deserialize, Serialize};
use indexmap::IndexMap;
use crate::agent_host::adapters::codex::generated::protocol::v2::ToolRequestUserInputAnswer;

/// EXPERIMENTAL. Response payload mapping question ids to answers.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ToolRequestUserInputResponse {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub answers: IndexMap<String, ToolRequestUserInputAnswer>,
}
