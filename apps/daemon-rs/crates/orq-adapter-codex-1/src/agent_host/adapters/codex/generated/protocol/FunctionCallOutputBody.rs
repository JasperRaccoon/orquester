//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/FunctionCallOutputBody.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::FunctionCallOutputContentItem;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum FunctionCallOutputBody {
    String(String),
    Array(Vec<FunctionCallOutputContentItem>),
}
impl Default for FunctionCallOutputBody {
    fn default() -> Self {
        Self::String(String::new())
    }
}
