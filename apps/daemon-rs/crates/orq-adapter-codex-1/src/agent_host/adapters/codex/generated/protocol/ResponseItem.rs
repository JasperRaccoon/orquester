//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/ResponseItem.ts
use serde::{Deserialize, Serialize};
use ::serde_json::Value;
use crate::agent_host::adapters::codex::generated::protocol::{AgentMessageInputContent, ConfigurationReasoning, ContentItem, FunctionCallOutputBody, InternalChatMessageMetadataPassthrough, LocalShellAction, LocalShellStatus, MessagePhase, ReasoningItemContent, ReasoningItemReasoningSummary, ResponseItemId, WebSearchAction};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum ResponseItem {
    #[serde(rename = "message")]
    Message {
        #[serde(default, deserialize_with = "crate::lenient::field", skip_serializing_if = "Option::is_none")]
        id: Option<ResponseItemId>,
        #[serde(default, deserialize_with = "crate::lenient::field")]
        role: String,
        #[serde(default, deserialize_with = "crate::lenient::field")]
        content: Vec<ContentItem>,
        #[serde(default, deserialize_with = "crate::lenient::field", skip_serializing_if = "Option::is_none")]
        phase: Option<MessagePhase>,
        #[serde(default, deserialize_with = "crate::lenient::field", skip_serializing_if = "Option::is_none")]
        internal_chat_message_metadata_passthrough: Option<InternalChatMessageMetadataPassthrough>,
    },
    #[serde(rename = "agent_message")]
    AgentMessage {
        #[serde(default, deserialize_with = "crate::lenient::field", skip_serializing_if = "Option::is_none")]
        id: Option<ResponseItemId>,
        #[serde(default, deserialize_with = "crate::lenient::field")]
        author: String,
        #[serde(default, deserialize_with = "crate::lenient::field")]
        recipient: String,
        #[serde(default, deserialize_with = "crate::lenient::field")]
        content: Vec<AgentMessageInputContent>,
        #[serde(default, deserialize_with = "crate::lenient::field", skip_serializing_if = "Option::is_none")]
        internal_chat_message_metadata_passthrough: Option<InternalChatMessageMetadataPassthrough>,
    },
    #[serde(rename = "reasoning")]
    Reasoning {
        #[serde(default, deserialize_with = "crate::lenient::field", skip_serializing_if = "Option::is_none")]
        id: Option<ResponseItemId>,
        #[serde(default, deserialize_with = "crate::lenient::field")]
        summary: Vec<ReasoningItemReasoningSummary>,
        #[serde(default, deserialize_with = "crate::lenient::field", skip_serializing_if = "Option::is_none")]
        content: Option<Vec<ReasoningItemContent>>,
        #[serde(default, deserialize_with = "crate::lenient::field")]
        encrypted_content: Option<String>,
        #[serde(default, deserialize_with = "crate::lenient::field", skip_serializing_if = "Option::is_none")]
        internal_chat_message_metadata_passthrough: Option<InternalChatMessageMetadataPassthrough>,
    },
    #[serde(rename = "local_shell_call")]
    LocalShellCall {
        /// Legacy id field retained for compatibility with older payloads.
        #[serde(default, deserialize_with = "crate::lenient::field", skip_serializing_if = "Option::is_none")]
        id: Option<ResponseItemId>,
        /// Set when using the Responses API.
        #[serde(default, deserialize_with = "crate::lenient::field")]
        call_id: Option<String>,
        #[serde(default, deserialize_with = "crate::lenient::field")]
        status: LocalShellStatus,
        #[serde(default, deserialize_with = "crate::lenient::field")]
        action: LocalShellAction,
        #[serde(default, deserialize_with = "crate::lenient::field", skip_serializing_if = "Option::is_none")]
        internal_chat_message_metadata_passthrough: Option<InternalChatMessageMetadataPassthrough>,
    },
    #[serde(rename = "function_call")]
    FunctionCall {
        #[serde(default, deserialize_with = "crate::lenient::field", skip_serializing_if = "Option::is_none")]
        id: Option<ResponseItemId>,
        #[serde(default, deserialize_with = "crate::lenient::field")]
        name: String,
        #[serde(default, deserialize_with = "crate::lenient::field", skip_serializing_if = "Option::is_none")]
        namespace: Option<String>,
        #[serde(default, deserialize_with = "crate::lenient::field")]
        arguments: String,
        #[serde(default, deserialize_with = "crate::lenient::field", skip_serializing_if = "Option::is_none")]
        encrypted_function_args: Option<Vec<String>>,
        #[serde(default, deserialize_with = "crate::lenient::field")]
        call_id: String,
        #[serde(default, deserialize_with = "crate::lenient::field", skip_serializing_if = "Option::is_none")]
        internal_chat_message_metadata_passthrough: Option<InternalChatMessageMetadataPassthrough>,
    },
    #[serde(rename = "tool_search_call")]
    ToolSearchCall {
        #[serde(default, deserialize_with = "crate::lenient::field", skip_serializing_if = "Option::is_none")]
        id: Option<ResponseItemId>,
        #[serde(default, deserialize_with = "crate::lenient::field")]
        call_id: Option<String>,
        #[serde(default, deserialize_with = "crate::lenient::field", skip_serializing_if = "Option::is_none")]
        status: Option<String>,
        #[serde(default, deserialize_with = "crate::lenient::field")]
        execution: String,
        #[serde(default)]
        arguments: Value,
        #[serde(default, deserialize_with = "crate::lenient::field", skip_serializing_if = "Option::is_none")]
        internal_chat_message_metadata_passthrough: Option<InternalChatMessageMetadataPassthrough>,
    },
    #[serde(rename = "function_call_output")]
    FunctionCallOutput {
        #[serde(default, deserialize_with = "crate::lenient::field", skip_serializing_if = "Option::is_none")]
        id: Option<ResponseItemId>,
        #[serde(default, deserialize_with = "crate::lenient::field", skip_serializing_if = "Option::is_none")]
        call_id: Option<String>,
        #[serde(default, deserialize_with = "crate::lenient::field", skip_serializing_if = "Option::is_none")]
        name: Option<String>,
        #[serde(default, deserialize_with = "crate::lenient::field", skip_serializing_if = "Option::is_none")]
        namespace: Option<String>,
        #[serde(default, deserialize_with = "crate::lenient::field")]
        output: FunctionCallOutputBody,
        #[serde(default, deserialize_with = "crate::lenient::field", skip_serializing_if = "Option::is_none")]
        internal_chat_message_metadata_passthrough: Option<InternalChatMessageMetadataPassthrough>,
    },
    #[serde(rename = "custom_tool_call")]
    CustomToolCall {
        #[serde(default, deserialize_with = "crate::lenient::field", skip_serializing_if = "Option::is_none")]
        id: Option<ResponseItemId>,
        #[serde(default, deserialize_with = "crate::lenient::field", skip_serializing_if = "Option::is_none")]
        status: Option<String>,
        #[serde(default, deserialize_with = "crate::lenient::field")]
        call_id: String,
        #[serde(default, deserialize_with = "crate::lenient::field")]
        name: String,
        #[serde(default, deserialize_with = "crate::lenient::field", skip_serializing_if = "Option::is_none")]
        namespace: Option<String>,
        #[serde(default, deserialize_with = "crate::lenient::field")]
        input: String,
        #[serde(default, deserialize_with = "crate::lenient::field", skip_serializing_if = "Option::is_none")]
        internal_chat_message_metadata_passthrough: Option<InternalChatMessageMetadataPassthrough>,
    },
    #[serde(rename = "custom_tool_call_output")]
    CustomToolCallOutput {
        #[serde(default, deserialize_with = "crate::lenient::field", skip_serializing_if = "Option::is_none")]
        id: Option<ResponseItemId>,
        #[serde(default, deserialize_with = "crate::lenient::field")]
        call_id: String,
        #[serde(default, deserialize_with = "crate::lenient::field", skip_serializing_if = "Option::is_none")]
        name: Option<String>,
        #[serde(default, deserialize_with = "crate::lenient::field")]
        output: FunctionCallOutputBody,
        #[serde(default, deserialize_with = "crate::lenient::field", skip_serializing_if = "Option::is_none")]
        internal_chat_message_metadata_passthrough: Option<InternalChatMessageMetadataPassthrough>,
    },
    #[serde(rename = "tool_search_output")]
    ToolSearchOutput {
        #[serde(default, deserialize_with = "crate::lenient::field", skip_serializing_if = "Option::is_none")]
        id: Option<ResponseItemId>,
        #[serde(default, deserialize_with = "crate::lenient::field")]
        call_id: Option<String>,
        #[serde(default, deserialize_with = "crate::lenient::field")]
        status: String,
        #[serde(default, deserialize_with = "crate::lenient::field")]
        execution: String,
        #[serde(default, deserialize_with = "crate::lenient::field")]
        tools: Vec<Value>,
        #[serde(default, deserialize_with = "crate::lenient::field", skip_serializing_if = "Option::is_none")]
        internal_chat_message_metadata_passthrough: Option<InternalChatMessageMetadataPassthrough>,
    },
    #[serde(rename = "web_search_call")]
    WebSearchCall {
        #[serde(default, deserialize_with = "crate::lenient::field", skip_serializing_if = "Option::is_none")]
        id: Option<ResponseItemId>,
        #[serde(default, deserialize_with = "crate::lenient::field", skip_serializing_if = "Option::is_none")]
        status: Option<String>,
        #[serde(default, deserialize_with = "crate::lenient::field", skip_serializing_if = "Option::is_none")]
        action: Option<WebSearchAction>,
        #[serde(default, deserialize_with = "crate::lenient::field", skip_serializing_if = "Option::is_none")]
        internal_chat_message_metadata_passthrough: Option<InternalChatMessageMetadataPassthrough>,
    },
    #[serde(rename = "image_generation_call")]
    ImageGenerationCall {
        #[serde(default, deserialize_with = "crate::lenient::field", skip_serializing_if = "Option::is_none")]
        id: Option<ResponseItemId>,
        #[serde(default, deserialize_with = "crate::lenient::field")]
        status: String,
        #[serde(default, deserialize_with = "crate::lenient::field", skip_serializing_if = "Option::is_none")]
        revised_prompt: Option<String>,
        #[serde(default, deserialize_with = "crate::lenient::field")]
        result: String,
        #[serde(default, deserialize_with = "crate::lenient::field", skip_serializing_if = "Option::is_none")]
        internal_chat_message_metadata_passthrough: Option<InternalChatMessageMetadataPassthrough>,
    },
    #[serde(rename = "compaction")]
    Compaction {
        #[serde(default, deserialize_with = "crate::lenient::field", skip_serializing_if = "Option::is_none")]
        id: Option<ResponseItemId>,
        #[serde(default, deserialize_with = "crate::lenient::field")]
        encrypted_content: String,
        #[serde(default, deserialize_with = "crate::lenient::field", skip_serializing_if = "Option::is_none")]
        internal_chat_message_metadata_passthrough: Option<InternalChatMessageMetadataPassthrough>,
    },
    #[serde(rename = "configuration_update")]
    ConfigurationUpdate {
        #[serde(default, deserialize_with = "crate::lenient::field")]
        reasoning: ConfigurationReasoning,
    },
    #[serde(rename = "compaction_trigger")]
    CompactionTrigger,
    #[serde(rename = "context_compaction")]
    ContextCompaction {
        #[serde(default, deserialize_with = "crate::lenient::field", skip_serializing_if = "Option::is_none")]
        id: Option<ResponseItemId>,
        #[serde(default, deserialize_with = "crate::lenient::field", skip_serializing_if = "Option::is_none")]
        encrypted_content: Option<String>,
        #[serde(default, deserialize_with = "crate::lenient::field", skip_serializing_if = "Option::is_none")]
        internal_chat_message_metadata_passthrough: Option<InternalChatMessageMetadataPassthrough>,
    },
    #[serde(rename = "other")]
    Other,
    /// A `type` this build does not know, or a member that does not read as its own: the object as it came.
    #[serde(untagged)]
    Unrecognized(Value),
}
impl Default for ResponseItem {
    fn default() -> Self {
        Self::Unrecognized(Value::Object(Default::default()))
    }
}
