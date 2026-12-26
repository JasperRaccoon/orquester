//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/ReasoningItemReasoningSummary.ts
use serde::{Deserialize, Serialize};
use ::serde_json::Value;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum ReasoningItemReasoningSummary {
    #[serde(rename = "summary_text")]
    SummaryText {
        #[serde(default, deserialize_with = "crate::lenient::field")]
        text: String,
    },
    /// A `type` this build does not know, or a member that does not read as its own: the object as it came.
    #[serde(untagged)]
    Unrecognized(Value),
}
impl Default for ReasoningItemReasoningSummary {
    fn default() -> Self {
        Self::Unrecognized(Value::Object(Default::default()))
    }
}
