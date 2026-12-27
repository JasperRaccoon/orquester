//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/McpElicitationConstOption.ts
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct McpElicitationConstOption {
    pub r#const: String,
    pub title: String,
}
