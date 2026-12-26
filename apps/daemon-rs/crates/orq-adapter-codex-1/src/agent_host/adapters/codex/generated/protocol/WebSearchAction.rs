//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/WebSearchAction.ts
use serde::{Deserialize, Serialize};
use ::serde_json::Value;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum WebSearchAction {
    #[serde(rename = "search")]
    Search {
        #[serde(default, deserialize_with = "crate::lenient::field", skip_serializing_if = "Option::is_none")]
        query: Option<String>,
        #[serde(default, deserialize_with = "crate::lenient::field", skip_serializing_if = "Option::is_none")]
        queries: Option<Vec<String>>,
    },
    #[serde(rename = "open_page")]
    OpenPage {
        #[serde(default, deserialize_with = "crate::lenient::field", skip_serializing_if = "Option::is_none")]
        url: Option<String>,
    },
    #[serde(rename = "find_in_page")]
    FindInPage {
        #[serde(default, deserialize_with = "crate::lenient::field", skip_serializing_if = "Option::is_none")]
        url: Option<String>,
        #[serde(default, deserialize_with = "crate::lenient::field", skip_serializing_if = "Option::is_none")]
        pattern: Option<String>,
    },
    #[serde(rename = "other")]
    Other,
    /// A `type` this build does not know, or a member that does not read as its own: the object as it came.
    #[serde(untagged)]
    Unrecognized(Value),
}
impl Default for WebSearchAction {
    fn default() -> Self {
        Self::Unrecognized(Value::Object(Default::default()))
    }
}
