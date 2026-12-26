//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/SandboxPolicy.ts
use serde::{Deserialize, Serialize};
use ::serde_json::Value;
use crate::agent_host::adapters::codex::generated::protocol::AbsolutePathBuf;
use crate::agent_host::adapters::codex::generated::protocol::v2::NetworkAccess;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all_fields = "camelCase")]
pub enum SandboxPolicy {
    #[serde(rename = "dangerFullAccess")]
    DangerFullAccess,
    #[serde(rename = "readOnly")]
    ReadOnly {
        #[serde(default, deserialize_with = "crate::lenient::field")]
        network_access: bool,
    },
    #[serde(rename = "externalSandbox")]
    ExternalSandbox {
        #[serde(default, deserialize_with = "crate::lenient::field")]
        network_access: NetworkAccess,
    },
    #[serde(rename = "workspaceWrite")]
    WorkspaceWrite {
        #[serde(default, deserialize_with = "crate::lenient::field")]
        writable_roots: Vec<AbsolutePathBuf>,
        #[serde(default, deserialize_with = "crate::lenient::field")]
        network_access: bool,
        #[serde(default, deserialize_with = "crate::lenient::field")]
        exclude_tmpdir_env_var: bool,
        #[serde(default, deserialize_with = "crate::lenient::field")]
        exclude_slash_tmp: bool,
    },
    /// A `type` this build does not know, or a member that does not read as its own: the object as it came.
    #[serde(untagged)]
    Unrecognized(Value),
}
impl Default for SandboxPolicy {
    fn default() -> Self {
        Self::Unrecognized(Value::Object(Default::default()))
    }
}
