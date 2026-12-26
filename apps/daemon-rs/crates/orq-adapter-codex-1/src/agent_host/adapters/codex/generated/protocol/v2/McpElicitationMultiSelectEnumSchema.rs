//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/McpElicitationMultiSelectEnumSchema.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::v2::{McpElicitationTitledMultiSelectEnumSchema, McpElicitationUntitledMultiSelectEnumSchema};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum McpElicitationMultiSelectEnumSchema {
    UntitledMultiSelectEnum(McpElicitationUntitledMultiSelectEnumSchema),
    TitledMultiSelectEnum(McpElicitationTitledMultiSelectEnumSchema),
}
