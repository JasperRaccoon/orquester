//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/CommandAction.ts
use serde::{Deserialize, Serialize};
use ::serde_json::Value;
use crate::agent_host::adapters::codex::generated::protocol::LegacyAppPathString;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum CommandAction {
    #[serde(rename = "read")]
    Read {
        #[serde(default, deserialize_with = "crate::lenient::field")]
        command: String,
        #[serde(default, deserialize_with = "crate::lenient::field")]
        name: String,
        #[serde(default, deserialize_with = "crate::lenient::field")]
        path: LegacyAppPathString,
        /// What this build does not know, as it came.
        #[serde(flatten)]
        extra: ::serde_json::Map<String, Value>,
    },
    #[serde(rename = "listFiles")]
    ListFiles {
        #[serde(default, deserialize_with = "crate::lenient::field")]
        command: String,
        #[serde(default, deserialize_with = "crate::lenient::field")]
        path: Option<String>,
        /// What this build does not know, as it came.
        #[serde(flatten)]
        extra: ::serde_json::Map<String, Value>,
    },
    #[serde(rename = "search")]
    Search {
        #[serde(default, deserialize_with = "crate::lenient::field")]
        command: String,
        #[serde(default, deserialize_with = "crate::lenient::field")]
        query: Option<String>,
        #[serde(default, deserialize_with = "crate::lenient::field")]
        path: Option<String>,
        /// What this build does not know, as it came.
        #[serde(flatten)]
        extra: ::serde_json::Map<String, Value>,
    },
    #[serde(rename = "unknown")]
    Unknown {
        #[serde(default, deserialize_with = "crate::lenient::field")]
        command: String,
        /// What this build does not know, as it came.
        #[serde(flatten)]
        extra: ::serde_json::Map<String, Value>,
    },
    /// A `type` this build does not know, or a member that does not read as its own: the object as it came.
    #[serde(untagged)]
    Unrecognized(Value),
}
impl Default for CommandAction {
    fn default() -> Self {
        Self::Unrecognized(Value::Object(Default::default()))
    }
}
