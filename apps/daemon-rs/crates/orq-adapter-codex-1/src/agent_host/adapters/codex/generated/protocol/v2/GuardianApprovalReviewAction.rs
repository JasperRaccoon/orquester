//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/GuardianApprovalReviewAction.ts
use serde::{Deserialize, Serialize};
use ::serde_json::Value;
use crate::agent_host::adapters::codex::generated::protocol::{AbsolutePathBuf, LegacyAppPathString};
use crate::agent_host::adapters::codex::generated::protocol::v2::{GuardianCommandSource, NetworkApprovalProtocol, RequestPermissionProfile};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all_fields = "camelCase")]
pub enum GuardianApprovalReviewAction {
    #[serde(rename = "command")]
    Command {
        #[serde(default, deserialize_with = "crate::lenient::field")]
        source: GuardianCommandSource,
        #[serde(default, deserialize_with = "crate::lenient::field")]
        command: String,
        #[serde(default, deserialize_with = "crate::lenient::field")]
        cwd: LegacyAppPathString,
    },
    #[serde(rename = "execve")]
    Execve {
        #[serde(default, deserialize_with = "crate::lenient::field")]
        source: GuardianCommandSource,
        #[serde(default, deserialize_with = "crate::lenient::field")]
        program: String,
        #[serde(default, deserialize_with = "crate::lenient::field")]
        argv: Vec<String>,
        #[serde(default, deserialize_with = "crate::lenient::field")]
        cwd: AbsolutePathBuf,
    },
    #[serde(rename = "writeStdin")]
    WriteStdin {
        #[serde(default, deserialize_with = "crate::lenient::field")]
        approval_id: String,
        #[serde(default, deserialize_with = "crate::lenient::field")]
        process_id: String,
        #[serde(default, deserialize_with = "crate::lenient::field")]
        stdin: String,
        #[serde(default, deserialize_with = "crate::lenient::field")]
        cwd: LegacyAppPathString,
    },
    #[serde(rename = "applyPatch")]
    ApplyPatch {
        #[serde(default, deserialize_with = "crate::lenient::field")]
        cwd: LegacyAppPathString,
        #[serde(default, deserialize_with = "crate::lenient::field")]
        files: Vec<LegacyAppPathString>,
    },
    #[serde(rename = "networkAccess")]
    NetworkAccess {
        #[serde(default, deserialize_with = "crate::lenient::field")]
        target: String,
        #[serde(default, deserialize_with = "crate::lenient::field")]
        host: String,
        #[serde(default, deserialize_with = "crate::lenient::field")]
        protocol: NetworkApprovalProtocol,
        #[serde(default, deserialize_with = "crate::lenient::field")]
        port: i64,
    },
    #[serde(rename = "mcpToolCall")]
    McpToolCall {
        #[serde(default, deserialize_with = "crate::lenient::field")]
        server: String,
        #[serde(default, deserialize_with = "crate::lenient::field")]
        tool_name: String,
        #[serde(default, deserialize_with = "crate::lenient::field")]
        connector_id: Option<String>,
        #[serde(default, deserialize_with = "crate::lenient::field")]
        connector_name: Option<String>,
        #[serde(default, deserialize_with = "crate::lenient::field")]
        tool_title: Option<String>,
    },
    #[serde(rename = "requestPermissions")]
    RequestPermissions {
        #[serde(default, deserialize_with = "crate::lenient::field")]
        reason: Option<String>,
        #[serde(default, deserialize_with = "crate::lenient::field")]
        permissions: RequestPermissionProfile,
    },
    /// A `type` this build does not know, or a member that does not read as its own: the object as it came.
    #[serde(untagged)]
    Unrecognized(Value),
}
impl Default for GuardianApprovalReviewAction {
    fn default() -> Self {
        Self::Unrecognized(Value::Object(Default::default()))
    }
}
