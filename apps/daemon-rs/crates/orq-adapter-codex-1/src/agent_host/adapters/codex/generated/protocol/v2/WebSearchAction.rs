//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/WebSearchAction.ts
use serde::{Deserialize, Serialize};
use ::serde_json::Value;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum WebSearchAction {
    #[serde(rename = "search")]
    Search {
        #[serde(default, deserialize_with = "crate::lenient::field")]
        query: Option<String>,
        #[serde(default, deserialize_with = "crate::lenient::field")]
        queries: Option<Vec<String>>,
        /// What this build does not know, as it came.
        #[serde(flatten)]
        extra: ::serde_json::Map<String, Value>,
    },
    #[serde(rename = "openPage")]
    OpenPage {
        #[serde(default, deserialize_with = "crate::lenient::field")]
        url: Option<String>,
        /// What this build does not know, as it came.
        #[serde(flatten)]
        extra: ::serde_json::Map<String, Value>,
    },
    #[serde(rename = "findInPage")]
    FindInPage {
        #[serde(default, deserialize_with = "crate::lenient::field")]
        url: Option<String>,
        #[serde(default, deserialize_with = "crate::lenient::field")]
        pattern: Option<String>,
        /// What this build does not know, as it came.
        #[serde(flatten)]
        extra: ::serde_json::Map<String, Value>,
    },
    #[serde(rename = "other")]
    Other {
        /// What this build does not know, as it came.
        #[serde(flatten)]
        extra: ::serde_json::Map<String, Value>,
    },
    /// A `type` this build does not know, or a member that does not read as its own: the object as it came.
    #[serde(untagged)]
    Unrecognized(Value),
}
impl Default for WebSearchAction {
    fn default() -> Self {
        Self::Unrecognized(Value::Object(Default::default()))
    }
}
