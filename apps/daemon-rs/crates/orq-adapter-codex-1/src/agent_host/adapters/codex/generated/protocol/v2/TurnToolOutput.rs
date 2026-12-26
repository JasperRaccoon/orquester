//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/TurnToolOutput.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::FunctionCallOutputBody;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TurnToolOutput {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub name: String,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub namespace: Option<String>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub output: FunctionCallOutputBody,
}
