//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/McpElicitationBooleanSchema.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::v2::McpElicitationBooleanType;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct McpElicitationBooleanSchema {
    pub r#type: McpElicitationBooleanType,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default: Option<bool>,
}
