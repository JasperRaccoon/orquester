//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/McpServerElicitationRequestResponse.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::serde_json::JsonValue;
use crate::agent_host::adapters::codex::generated::protocol::v2::McpServerElicitationAction;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct McpServerElicitationRequestResponse {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub action: McpServerElicitationAction,
    /// Structured user input for accepted elicitations, mirroring RMCP `CreateElicitationResult`.
    ///
    /// This is nullable because decline/cancel responses have no content.
    pub content: Option<JsonValue>,
    /// Optional client metadata for form-mode action handling.
    pub _meta: Option<JsonValue>,
}
