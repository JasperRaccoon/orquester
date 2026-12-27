//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/McpResourceReadResponse.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::ResourceContent;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct McpResourceReadResponse {
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub contents: Vec<ResourceContent>,
    /// Originating call when the server applied app-specific resource scoping.
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub origin_call_id: Option<String>,
}
