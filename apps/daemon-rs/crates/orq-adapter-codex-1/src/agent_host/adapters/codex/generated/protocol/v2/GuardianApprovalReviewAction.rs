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
        #[serde(default)]
        source: GuardianCommandSource,
        #[serde(default)]
        command: String,
        #[serde(default)]
        cwd: LegacyAppPathString,
    },
    #[serde(rename = "execve")]
    Execve {
        #[serde(default)]
        source: GuardianCommandSource,
        #[serde(default)]
        program: String,
        #[serde(default)]
        argv: Vec<String>,
        #[serde(default)]
        cwd: AbsolutePathBuf,
    },
    #[serde(rename = "writeStdin")]
    WriteStdin {
        #[serde(default)]
        approval_id: String,
        #[serde(default)]
        process_id: String,
        #[serde(default)]
        stdin: String,
        #[serde(default)]
        cwd: LegacyAppPathString,
    },
    #[serde(rename = "applyPatch")]
    ApplyPatch {
        #[serde(default)]
        cwd: LegacyAppPathString,
        #[serde(default)]
        files: Vec<LegacyAppPathString>,
    },
    #[serde(rename = "networkAccess")]
    NetworkAccess {
        #[serde(default)]
        target: String,
        #[serde(default)]
        host: String,
        #[serde(default)]
        protocol: NetworkApprovalProtocol,
        #[serde(default)]
        port: i64,
    },
    #[serde(rename = "mcpToolCall")]
    McpToolCall {
        #[serde(default)]
        server: String,
        #[serde(default)]
        tool_name: String,
        connector_id: Option<String>,
        connector_name: Option<String>,
        tool_title: Option<String>,
    },
    #[serde(rename = "requestPermissions")]
    RequestPermissions {
        reason: Option<String>,
        #[serde(default)]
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
