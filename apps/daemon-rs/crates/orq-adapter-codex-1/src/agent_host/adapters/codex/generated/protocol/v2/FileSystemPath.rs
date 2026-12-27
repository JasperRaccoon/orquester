//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/FileSystemPath.ts
use serde::{Deserialize, Serialize};
use ::serde_json::Value;
use crate::agent_host::adapters::codex::generated::protocol::LegacyAppPathString;
use crate::agent_host::adapters::codex::generated::protocol::v2::FileSystemSpecialPath;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum FileSystemPath {
    #[serde(rename = "path")]
    Path {
        #[serde(default, deserialize_with = "crate::lenient::field")]
        path: LegacyAppPathString,
    },
    #[serde(rename = "glob_pattern")]
    GlobPattern {
        #[serde(default, deserialize_with = "crate::lenient::field")]
        pattern: String,
    },
    #[serde(rename = "special")]
    Special {
        #[serde(default, deserialize_with = "crate::lenient::field")]
        value: FileSystemSpecialPath,
    },
    /// A `type` this build does not know, or a member that does not read as its own: the object as it came.
    #[serde(untagged)]
    Unrecognized(Value),
}
impl Default for FileSystemPath {
    fn default() -> Self {
        Self::Unrecognized(Value::Object(Default::default()))
    }
}
