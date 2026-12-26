//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/McpElicitationSchema.ts
use serde::{Deserialize, Serialize};
use indexmap::IndexMap;
use crate::agent_host::adapters::codex::generated::protocol::v2::{McpElicitationObjectType, McpElicitationPrimitiveSchema};

/// Typed form schema for MCP `elicitation/create` requests.
///
/// This matches the `requestedSchema` shape from the MCP 2025-11-25
/// `ElicitRequestFormParams` schema.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct McpElicitationSchema {
    #[serde(rename = "$schema", deserialize_with = "crate::lenient::field", skip_serializing_if = "Option::is_none")]
    pub schema: Option<String>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub r#type: McpElicitationObjectType,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub properties: IndexMap<String, McpElicitationPrimitiveSchema>,
    #[serde(deserialize_with = "crate::lenient::field", skip_serializing_if = "Option::is_none")]
    pub required: Option<Vec<String>>,
}
