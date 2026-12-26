//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/ServerRequest.ts
use serde::{Deserialize, Serialize};
use ::serde_json::Value;
use crate::agent_host::adapters::codex::generated::protocol::{ApplyPatchApprovalParams, ExecCommandApprovalParams, RequestId};
use crate::agent_host::adapters::codex::generated::protocol::v2::{AttestationGenerateParams, ChatgptAuthTokensRefreshParams, CommandExecutionRequestApprovalParams, CurrentTimeReadParams, DynamicToolCallParams, FileChangeRequestApprovalParams, McpServerElicitationRequestParams, PermissionsRequestApprovalParams, ToolRequestUserInputParams};

/// Request initiated from the server and sent to the client.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "method")]
pub enum ServerRequest {
    #[serde(rename = "item/commandExecution/requestApproval")]
    ItemCommandExecutionRequestApproval {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: CommandExecutionRequestApprovalParams,
    },
    #[serde(rename = "item/fileChange/requestApproval")]
    ItemFileChangeRequestApproval {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: FileChangeRequestApprovalParams,
    },
    #[serde(rename = "item/tool/requestUserInput")]
    ItemToolRequestUserInput {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: ToolRequestUserInputParams,
    },
    #[serde(rename = "mcpServer/elicitation/request")]
    McpServerElicitationRequest {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: McpServerElicitationRequestParams,
    },
    #[serde(rename = "item/permissions/requestApproval")]
    ItemPermissionsRequestApproval {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: PermissionsRequestApprovalParams,
    },
    #[serde(rename = "item/tool/call")]
    ItemToolCall {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: DynamicToolCallParams,
    },
    #[serde(rename = "account/chatgptAuthTokens/refresh")]
    AccountChatgptAuthTokensRefresh {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: ChatgptAuthTokensRefreshParams,
    },
    #[serde(rename = "attestation/generate")]
    AttestationGenerate {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: AttestationGenerateParams,
    },
    #[serde(rename = "currentTime/read")]
    CurrentTimeRead {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: CurrentTimeReadParams,
    },
    #[serde(rename = "applyPatchApproval")]
    ApplyPatchApproval {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: ApplyPatchApprovalParams,
    },
    #[serde(rename = "execCommandApproval")]
    ExecCommandApproval {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: ExecCommandApprovalParams,
    },
    /// A `method` this build does not know, or a member that does not read as its own: the object as it came.
    #[serde(untagged)]
    Unrecognized(Value),
}
impl Default for ServerRequest {
    fn default() -> Self {
        Self::Unrecognized(Value::Object(Default::default()))
    }
}
