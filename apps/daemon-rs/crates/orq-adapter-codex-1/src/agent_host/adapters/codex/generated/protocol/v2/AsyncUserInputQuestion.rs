//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/AsyncUserInputQuestion.ts
use serde::{Deserialize, Serialize};
use ::serde_json::Value;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AsyncUserInputQuestion {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub title: String,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub options: Option<Vec<String>>,
    /// What this build does not know, as it came.
    #[serde(flatten)]
    pub extra: ::serde_json::Map<String, Value>,
}
