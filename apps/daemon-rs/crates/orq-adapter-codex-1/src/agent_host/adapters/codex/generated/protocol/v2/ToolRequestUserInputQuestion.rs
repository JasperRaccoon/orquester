//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ToolRequestUserInputQuestion.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::v2::ToolRequestUserInputOption;

/// EXPERIMENTAL. Represents one request_user_input question and its required options.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ToolRequestUserInputQuestion {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub id: String,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub header: String,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub question: String,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub is_other: bool,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub is_secret: bool,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub options: Option<Vec<ToolRequestUserInputOption>>,
}
