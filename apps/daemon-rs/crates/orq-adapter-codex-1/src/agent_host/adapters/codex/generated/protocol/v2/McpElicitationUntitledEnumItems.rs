//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/McpElicitationUntitledEnumItems.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::v2::McpElicitationStringType;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct McpElicitationUntitledEnumItems {
    pub r#type: McpElicitationStringType,
    pub r#enum: Vec<String>,
}
