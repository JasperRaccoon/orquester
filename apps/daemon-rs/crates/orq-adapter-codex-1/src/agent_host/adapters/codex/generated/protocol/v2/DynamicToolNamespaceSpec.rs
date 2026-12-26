//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/DynamicToolNamespaceSpec.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::v2::DynamicToolNamespaceTool;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DynamicToolNamespaceSpec {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub name: String,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub description: String,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub tools: Vec<DynamicToolNamespaceTool>,
}
