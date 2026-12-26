//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/ClientNotification.ts
use serde::{Deserialize, Serialize};
use ::serde_json::Value;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "method")]
pub enum ClientNotification {
    #[serde(rename = "initialized")]
    Initialized,
    /// A `method` this build does not know, or a member that does not read as its own: the object as it came.
    #[serde(untagged)]
    Unrecognized(Value),
}
impl Default for ClientNotification {
    fn default() -> Self {
        Self::Unrecognized(Value::Object(Default::default()))
    }
}
