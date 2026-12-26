//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ReviewTarget.ts
use serde::{Deserialize, Serialize};
use ::serde_json::Value;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum ReviewTarget {
    #[serde(rename = "uncommittedChanges")]
    UncommittedChanges,
    #[serde(rename = "baseBranch")]
    BaseBranch {
        #[serde(default)]
        branch: String,
    },
    #[serde(rename = "commit")]
    Commit {
        #[serde(default)]
        sha: String,
        /// Optional human-readable label (e.g., commit subject) for UIs.
        title: Option<String>,
    },
    #[serde(rename = "custom")]
    Custom {
        #[serde(default)]
        instructions: String,
    },
    /// A `type` this build does not know, or a member that does not read as its own: the object as it came.
    #[serde(untagged)]
    Unrecognized(Value),
}
impl Default for ReviewTarget {
    fn default() -> Self {
        Self::Unrecognized(Value::Object(Default::default()))
    }
}
