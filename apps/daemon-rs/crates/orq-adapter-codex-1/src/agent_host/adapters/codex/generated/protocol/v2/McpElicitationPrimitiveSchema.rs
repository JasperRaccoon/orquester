//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/McpElicitationPrimitiveSchema.ts
use serde::{Deserialize, Serialize};
use ::serde_json::Value;
use crate::agent_host::adapters::codex::generated::protocol::v2::{McpElicitationBooleanSchema, McpElicitationEnumSchema, McpElicitationNumberSchema, McpElicitationStringSchema};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum McpElicitationPrimitiveSchema {
    Enum(McpElicitationEnumSchema),
    String(McpElicitationStringSchema),
    Number(McpElicitationNumberSchema),
    Boolean(McpElicitationBooleanSchema),
    /// A field schema of another shape, as it came.
    Unrecognized(Value),
}
impl Default for McpElicitationPrimitiveSchema {
    fn default() -> Self {
        Self::Unrecognized(Value::Null)
    }
}
