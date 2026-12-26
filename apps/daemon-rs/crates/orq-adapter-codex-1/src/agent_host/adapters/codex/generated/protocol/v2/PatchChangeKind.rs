//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/PatchChangeKind.ts
use serde::{Deserialize, Serialize};
use ::serde_json::Value;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum PatchChangeKind {
    #[serde(rename = "add")]
    Add {
        /// What this build does not know, as it came.
        #[serde(flatten)]
        extra: ::serde_json::Map<String, Value>,
    },
    #[serde(rename = "delete")]
    Delete {
        /// What this build does not know, as it came.
        #[serde(flatten)]
        extra: ::serde_json::Map<String, Value>,
    },
    #[serde(rename = "update")]
    Update {
        #[serde(default, deserialize_with = "crate::lenient::field")]
        move_path: Option<String>,
        /// What this build does not know, as it came.
        #[serde(flatten)]
        extra: ::serde_json::Map<String, Value>,
    },
    /// A `type` this build does not know, or a member that does not read as its own: the object as it came.
    #[serde(untagged)]
    Unrecognized(Value),
}
impl Default for PatchChangeKind {
    fn default() -> Self {
        Self::Unrecognized(Value::Object(Default::default()))
    }
}
