//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/TurnToolOutput.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::FunctionCallOutputBody;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TurnToolOutput {
    pub name: String,
    pub namespace: Option<String>,
    pub output: FunctionCallOutputBody,
}
