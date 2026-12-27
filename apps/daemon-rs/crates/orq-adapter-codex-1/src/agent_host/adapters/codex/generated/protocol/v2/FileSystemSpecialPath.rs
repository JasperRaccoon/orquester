//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/FileSystemSpecialPath.ts
use serde::{Deserialize, Serialize};
use ::serde_json::Value;
use crate::agent_host::adapters::codex::generated::protocol::LegacyAppPathString;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind")]
pub enum FileSystemSpecialPath {
    #[serde(rename = "root")]
    Root,
    #[serde(rename = "minimal")]
    Minimal,
    #[serde(rename = "project_roots")]
    ProjectRoots {
        #[serde(default, deserialize_with = "crate::lenient::field")]
        subpath: Option<LegacyAppPathString>,
    },
    #[serde(rename = "tmpdir")]
    Tmpdir,
    #[serde(rename = "slash_tmp")]
    SlashTmp,
    #[serde(rename = "unknown")]
    Unknown {
        #[serde(default, deserialize_with = "crate::lenient::field")]
        path: String,
        #[serde(default, deserialize_with = "crate::lenient::field")]
        subpath: Option<LegacyAppPathString>,
    },
    /// A `kind` this build does not know, or a member that does not read as its own: the object as it came.
    #[serde(untagged)]
    Unrecognized(Value),
}
impl Default for FileSystemSpecialPath {
    fn default() -> Self {
        Self::Unrecognized(Value::Object(Default::default()))
    }
}
