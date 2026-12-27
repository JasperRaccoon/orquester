//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/LocalShellAction.ts
use serde::{Deserialize, Serialize};
use ::serde_json::Value;
use crate::agent_host::adapters::codex::generated::protocol::LocalShellExecAction;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum LocalShellAction {
    #[serde(rename = "exec")]
    Exec(LocalShellExecAction),
    /// A `type` this build does not know, or a member that does not read as its own: the object as it came.
    #[serde(untagged)]
    Unrecognized(Value),
}
impl Default for LocalShellAction {
    fn default() -> Self {
        Self::Unrecognized(Value::Object(Default::default()))
    }
}
