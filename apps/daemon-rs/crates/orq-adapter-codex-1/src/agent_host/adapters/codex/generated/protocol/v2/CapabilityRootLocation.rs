//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/CapabilityRootLocation.ts
use serde::{Deserialize, Serialize};
use ::serde_json::Value;

/// Location used to resolve a selected capability root.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all_fields = "camelCase")]
pub enum CapabilityRootLocation {
    #[serde(rename = "environment")]
    Environment {
        #[serde(default, deserialize_with = "crate::lenient::field")]
        environment_id: String,
        /// Absolute path for the root in the selected environment.
        #[serde(default, deserialize_with = "crate::lenient::field")]
        path: String,
    },
    /// A `type` this build does not know, or a member that does not read as its own: the object as it came.
    #[serde(untagged)]
    Unrecognized(Value),
}
impl Default for CapabilityRootLocation {
    fn default() -> Self {
        Self::Unrecognized(Value::Object(Default::default()))
    }
}
