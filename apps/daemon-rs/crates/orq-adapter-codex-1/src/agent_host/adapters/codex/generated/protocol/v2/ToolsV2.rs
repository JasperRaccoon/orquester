//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ToolsV2.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::WebSearchToolConfig;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ToolsV2 {
    pub web_search: Option<WebSearchToolConfig>,
}
