//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/DynamicToolSpec.ts
use serde::{Deserialize, Serialize};
use ::serde_json::Value;
use crate::agent_host::adapters::codex::generated::protocol::v2::{DynamicToolFunctionSpec, DynamicToolNamespaceSpec};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum DynamicToolSpec {
    #[serde(rename = "function")]
    Function(DynamicToolFunctionSpec),
    #[serde(rename = "namespace")]
    Namespace(DynamicToolNamespaceSpec),
    /// A `type` this build does not know, or a member that does not read as its own: the object as it came.
    #[serde(untagged)]
    Unrecognized(Value),
}
impl Default for DynamicToolSpec {
    fn default() -> Self {
        Self::Unrecognized(Value::Object(Default::default()))
    }
}
