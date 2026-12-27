//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ThreadStatus.ts
use serde::{Deserialize, Serialize};
use ::serde_json::Value;
use crate::agent_host::adapters::codex::generated::protocol::v2::ThreadActiveFlag;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all_fields = "camelCase")]
pub enum ThreadStatus {
    #[serde(rename = "notLoaded")]
    NotLoaded,
    #[serde(rename = "idle")]
    Idle,
    #[serde(rename = "systemError")]
    SystemError,
    #[serde(rename = "active")]
    Active {
        #[serde(default, deserialize_with = "crate::lenient::field")]
        active_flags: Vec<ThreadActiveFlag>,
    },
    /// A `type` this build does not know, or a member that does not read as its own: the object as it came.
    #[serde(untagged)]
    Unrecognized(Value),
}
impl Default for ThreadStatus {
    fn default() -> Self {
        Self::Unrecognized(Value::Object(Default::default()))
    }
}
