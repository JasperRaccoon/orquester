//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/ParsedCommand.ts
use serde::{Deserialize, Serialize};
use ::serde_json::Value;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum ParsedCommand {
    #[serde(rename = "read")]
    Read {
        #[serde(default, deserialize_with = "crate::lenient::field")]
        cmd: String,
        #[serde(default, deserialize_with = "crate::lenient::field")]
        name: String,
        /// (Best effort) Path to the file being read by the command. When
        /// possible, this is an absolute path, though when relative, it should
        /// be resolved against the `cwd`` that will be used to run the command
        /// to derive the absolute path.
        #[serde(default, deserialize_with = "crate::lenient::field")]
        path: String,
    },
    #[serde(rename = "list_files")]
    ListFiles {
        #[serde(default, deserialize_with = "crate::lenient::field")]
        cmd: String,
        #[serde(default, deserialize_with = "crate::lenient::field")]
        path: Option<String>,
    },
    #[serde(rename = "search")]
    Search {
        #[serde(default, deserialize_with = "crate::lenient::field")]
        cmd: String,
        #[serde(default, deserialize_with = "crate::lenient::field")]
        query: Option<String>,
        #[serde(default, deserialize_with = "crate::lenient::field")]
        path: Option<String>,
    },
    #[serde(rename = "unknown")]
    Unknown {
        #[serde(default, deserialize_with = "crate::lenient::field")]
        cmd: String,
    },
    /// A `type` this build does not know, or a member that does not read as its own: the object as it came.
    #[serde(untagged)]
    Unrecognized(Value),
}
impl Default for ParsedCommand {
    fn default() -> Self {
        Self::Unrecognized(Value::Object(Default::default()))
    }
}
