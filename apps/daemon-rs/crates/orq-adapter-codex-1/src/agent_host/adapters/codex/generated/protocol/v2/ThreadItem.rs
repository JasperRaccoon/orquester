//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ThreadItem.ts
use serde::{Deserialize, Serialize};
use ::serde_json::Value;
use indexmap::IndexMap;
use crate::agent_host::adapters::codex::generated::protocol::{FunctionCallOutputBody, ImageGenerationItem, LegacyAppPathString, MessagePhase, ReasoningEffort, SleepItem, WebSearchItem};
use crate::agent_host::adapters::codex::generated::protocol::serde_json::JsonValue;
use crate::agent_host::adapters::codex::generated::protocol::v2::{AgentMessageDelivery, AsyncUserInputQuestion, CollabAgentState, CollabAgentTool, CollabAgentToolCallStatus, CommandAction, CommandExecutionSource, CommandExecutionStatus, DynamicToolCallOutputContentItem, DynamicToolCallStatus, FileUpdateChange, HookPromptFragment, McpToolCallAppContext, McpToolCallError, McpToolCallResult, McpToolCallStatus, MemoryCitation, PatchApplyStatus, SubAgentActivityKind, UserInput};

/// `ThreadItem`'s `userMessage`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ThreadItemUserMessage {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub id: String,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub client_id: Option<String>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub content: Vec<UserInput>,
}

/// `ThreadItem`'s `hookPrompt`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ThreadItemHookPrompt {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub id: String,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub fragments: Vec<HookPromptFragment>,
}

/// `ThreadItem`'s `agentMessage`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ThreadItemAgentMessage {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub id: String,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub text: String,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub phase: Option<MessagePhase>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub memory_citation: Option<MemoryCitation>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub delivery: Option<AgentMessageDelivery>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub questions: Option<Vec<AsyncUserInputQuestion>>,
}

/// `ThreadItem`'s `functionCallOutput`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ThreadItemFunctionCallOutput {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub id: String,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub name: String,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub namespace: Option<String>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub output: FunctionCallOutputBody,
}

/// `ThreadItem`'s `plan`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ThreadItemPlan {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub id: String,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub text: String,
}

/// `ThreadItem`'s `reasoning`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ThreadItemReasoning {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub id: String,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub summary: Vec<String>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub content: Vec<String>,
}

/// `ThreadItem`'s `commandExecution`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ThreadItemCommandExecution {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub id: String,
    /// Trusted first-party plugin id when this command resolves to one plugin script.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub plugin_id: Option<String>,
    /// Safe plugin-relative path when this command resolves to one plugin script.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub script_path: Option<String>,
    /// The command to be executed.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub command: String,
    /// The command's working directory.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub cwd: LegacyAppPathString,
    /// Identifier for the underlying PTY process (when available).
    #[serde(deserialize_with = "crate::lenient::field")]
    pub process_id: Option<String>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub source: CommandExecutionSource,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub status: CommandExecutionStatus,
    /// A best-effort parsing of the command to understand the action(s) it will perform.
    /// This returns a list of CommandAction objects because a single shell command may
    /// be composed of many commands piped together.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub command_actions: Vec<CommandAction>,
    /// The command's output, aggregated from stdout and stderr.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub aggregated_output: Option<String>,
    /// The command's exit code.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub exit_code: Option<i64>,
    /// The duration of the command execution in milliseconds.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub duration_ms: Option<i64>,
}

/// `ThreadItem`'s `fileChange`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ThreadItemFileChange {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub id: String,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub changes: Vec<FileUpdateChange>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub status: PatchApplyStatus,
}

/// `ThreadItem`'s `mcpToolCall`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ThreadItemMcpToolCall {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub id: String,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub server: String,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub tool: String,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub status: McpToolCallStatus,
    pub arguments: JsonValue,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub app_context: Option<McpToolCallAppContext>,
    /// Deprecated: use `appContext.resourceUri` instead.
    #[serde(deserialize_with = "crate::lenient::field", skip_serializing_if = "Option::is_none")]
    pub mcp_app_resource_uri: Option<String>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub plugin_id: Option<String>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub read_only_hint: Option<bool>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub result: Option<McpToolCallResult>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub error: Option<McpToolCallError>,
    /// The duration of the MCP tool call in milliseconds.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub duration_ms: Option<i64>,
}

/// `ThreadItem`'s `dynamicToolCall`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ThreadItemDynamicToolCall {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub id: String,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub namespace: Option<String>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub tool: String,
    pub arguments: JsonValue,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub status: DynamicToolCallStatus,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub content_items: Option<Vec<DynamicToolCallOutputContentItem>>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub success: Option<bool>,
    /// The duration of the dynamic tool call in milliseconds.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub duration_ms: Option<i64>,
}

/// `ThreadItem`'s `collabAgentToolCall`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ThreadItemCollabAgentToolCall {
    /// Unique identifier for this collab tool call.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub id: String,
    /// Name of the collab tool that was invoked.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub tool: CollabAgentTool,
    /// Current status of the collab tool call.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub status: CollabAgentToolCallStatus,
    /// Thread ID of the agent issuing the collab request.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub sender_thread_id: String,
    /// Thread ID of the receiving agent, when applicable. In case of spawn operation,
    /// this corresponds to the newly spawned agent.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub receiver_thread_ids: Vec<String>,
    /// Prompt text sent as part of the collab tool call, when available.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub prompt: Option<String>,
    /// Model requested for the spawned agent, when applicable.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub model: Option<String>,
    /// Reasoning effort requested for the spawned agent, when applicable.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub reasoning_effort: Option<ReasoningEffort>,
    /// Last known status of the target agents, when available.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub agents_states: IndexMap<String, CollabAgentState>,
}

/// `ThreadItem`'s `subAgentActivity`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ThreadItemSubAgentActivity {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub id: String,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub kind: SubAgentActivityKind,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub agent_thread_id: String,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub agent_path: String,
}

/// `ThreadItem`'s `imageView`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ThreadItemImageView {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub id: String,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub path: LegacyAppPathString,
}

/// `ThreadItem`'s `enteredReviewMode`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ThreadItemEnteredReviewMode {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub id: String,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub review: String,
}

/// `ThreadItem`'s `exitedReviewMode`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ThreadItemExitedReviewMode {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub id: String,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub review: String,
}

/// `ThreadItem`'s `contextCompaction`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ThreadItemContextCompaction {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub id: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum ThreadItem {
    #[serde(rename = "userMessage")]
    UserMessage(ThreadItemUserMessage),
    #[serde(rename = "hookPrompt")]
    HookPrompt(ThreadItemHookPrompt),
    #[serde(rename = "agentMessage")]
    AgentMessage(ThreadItemAgentMessage),
    #[serde(rename = "functionCallOutput")]
    FunctionCallOutput(ThreadItemFunctionCallOutput),
    #[serde(rename = "plan")]
    Plan(ThreadItemPlan),
    #[serde(rename = "reasoning")]
    Reasoning(ThreadItemReasoning),
    #[serde(rename = "commandExecution")]
    CommandExecution(ThreadItemCommandExecution),
    #[serde(rename = "fileChange")]
    FileChange(ThreadItemFileChange),
    #[serde(rename = "mcpToolCall")]
    McpToolCall(ThreadItemMcpToolCall),
    #[serde(rename = "dynamicToolCall")]
    DynamicToolCall(ThreadItemDynamicToolCall),
    #[serde(rename = "collabAgentToolCall")]
    CollabAgentToolCall(ThreadItemCollabAgentToolCall),
    #[serde(rename = "subAgentActivity")]
    SubAgentActivity(ThreadItemSubAgentActivity),
    #[serde(rename = "webSearch")]
    WebSearch(WebSearchItem),
    #[serde(rename = "imageView")]
    ImageView(ThreadItemImageView),
    #[serde(rename = "sleep")]
    Sleep(SleepItem),
    #[serde(rename = "imageGeneration")]
    ImageGeneration(ImageGenerationItem),
    #[serde(rename = "enteredReviewMode")]
    EnteredReviewMode(ThreadItemEnteredReviewMode),
    #[serde(rename = "exitedReviewMode")]
    ExitedReviewMode(ThreadItemExitedReviewMode),
    #[serde(rename = "contextCompaction")]
    ContextCompaction(ThreadItemContextCompaction),
    /// A `type` this build does not know, or a member that does not read as its own: the object as it came.
    #[serde(untagged)]
    Unrecognized(Value),
}
impl Default for ThreadItem {
    fn default() -> Self {
        Self::Unrecognized(Value::Object(Default::default()))
    }
}
