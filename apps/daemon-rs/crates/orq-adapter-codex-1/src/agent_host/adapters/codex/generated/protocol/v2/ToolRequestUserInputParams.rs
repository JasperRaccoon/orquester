//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ToolRequestUserInputParams.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::v2::ToolRequestUserInputQuestion;

/// EXPERIMENTAL. Params sent with a request_user_input event.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ToolRequestUserInputParams {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub thread_id: String,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub turn_id: String,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub item_id: String,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub questions: Vec<ToolRequestUserInputQuestion>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub is_blocking: bool,
    /// @deprecated Use `isBlocking` to decide whether the request should block.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub auto_resolution_ms: Option<i64>,
}
