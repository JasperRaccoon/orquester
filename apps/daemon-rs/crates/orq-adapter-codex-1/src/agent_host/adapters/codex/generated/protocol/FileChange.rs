//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/FileChange.ts
use serde::{Deserialize, Serialize};
use ::serde_json::Value;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum FileChange {
    #[serde(rename = "add")]
    Add {
        #[serde(default)]
        content: String,
    },
    #[serde(rename = "delete")]
    Delete {
        #[serde(default)]
        content: String,
    },
    #[serde(rename = "update")]
    Update {
        #[serde(default)]
        unified_diff: String,
        move_path: Option<String>,
    },
    /// A `type` this build does not know, or a member that does not read as its own: the object as it came.
    #[serde(untagged)]
    Unrecognized(Value),
}
impl Default for FileChange {
    fn default() -> Self {
        Self::Unrecognized(Value::Object(Default::default()))
    }
}
