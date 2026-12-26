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
        #[serde(default, deserialize_with = "crate::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "crate::lenient::field")]
        params: CommandExecutionRequestApprovalParams,
    },
    #[serde(rename = "item/fileChange/requestApproval")]
    ItemFileChangeRequestApproval {
        #[serde(default, deserialize_with = "crate::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "crate::lenient::field")]
        params: FileChangeRequestApprovalParams,
    },
    #[serde(rename = "item/tool/requestUserInput")]
    ItemToolRequestUserInput {
        #[serde(default, deserialize_with = "crate::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "crate::lenient::field")]
        params: ToolRequestUserInputParams,
    },
    #[serde(rename = "mcpServer/elicitation/request")]
    McpServerElicitationRequest {
        #[serde(default, deserialize_with = "crate::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "crate::lenient::field")]
        params: McpServerElicitationRequestParams,
    },
    #[serde(rename = "item/permissions/requestApproval")]
    ItemPermissionsRequestApproval {
        #[serde(default, deserialize_with = "crate::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "crate::lenient::field")]
        params: PermissionsRequestApprovalParams,
    },
    #[serde(rename = "item/tool/call")]
    ItemToolCall {
        #[serde(default, deserialize_with = "crate::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "crate::lenient::field")]
        params: DynamicToolCallParams,
    },
    #[serde(rename = "account/chatgptAuthTokens/refresh")]
    AccountChatgptAuthTokensRefresh {
        #[serde(default, deserialize_with = "crate::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "crate::lenient::field")]
        params: ChatgptAuthTokensRefreshParams,
    },
    #[serde(rename = "attestation/generate")]
    AttestationGenerate {
        #[serde(default, deserialize_with = "crate::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "crate::lenient::field")]
        params: AttestationGenerateParams,
    },
    #[serde(rename = "currentTime/read")]
    CurrentTimeRead {
        #[serde(default, deserialize_with = "crate::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "crate::lenient::field")]
        params: CurrentTimeReadParams,
    },
    #[serde(rename = "applyPatchApproval")]
    ApplyPatchApproval {
        #[serde(default, deserialize_with = "crate::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "crate::lenient::field")]
        params: ApplyPatchApprovalParams,
    },
    #[serde(rename = "execCommandApproval")]
    ExecCommandApproval {
        #[serde(default, deserialize_with = "crate::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "crate::lenient::field")]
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
