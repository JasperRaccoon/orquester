//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ThreadRealtimeBemItemPresentation.ts
use serde::{Deserialize, Serialize};
use ::serde_json::Value;

/// EXPERIMENTAL - how an existing agent item appears in a realtime conversation.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum ThreadRealtimeBemItemPresentation {
    #[serde(rename = "wholeItem")]
    WholeItem,
    #[serde(rename = "inlineMarkdown")]
    InlineMarkdown,
    #[serde(rename = "inlineVisualization")]
    InlineVisualization {
        #[serde(default, deserialize_with = "crate::lenient::field")]
        index: i64,
    },
    /// A `type` this build does not know, or a member that does not read as its own: the object as it came.
    #[serde(untagged)]
    Unrecognized(Value),
}
impl Default for ThreadRealtimeBemItemPresentation {
    fn default() -> Self {
        Self::Unrecognized(Value::Object(Default::default()))
    }
}
