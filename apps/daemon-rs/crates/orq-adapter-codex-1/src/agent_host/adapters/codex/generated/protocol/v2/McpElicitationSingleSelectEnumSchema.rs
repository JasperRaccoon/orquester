//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/McpElicitationSingleSelectEnumSchema.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::v2::{McpElicitationTitledSingleSelectEnumSchema, McpElicitationUntitledSingleSelectEnumSchema};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum McpElicitationSingleSelectEnumSchema {
    UntitledSingleSelectEnum(McpElicitationUntitledSingleSelectEnumSchema),
    TitledSingleSelectEnum(McpElicitationTitledSingleSelectEnumSchema),
}
