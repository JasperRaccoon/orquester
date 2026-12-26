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
    pub id: String,
    pub client_id: Option<String>,
    pub content: Vec<UserInput>,
}

/// `ThreadItem`'s `hookPrompt`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ThreadItemHookPrompt {
    pub id: String,
    pub fragments: Vec<HookPromptFragment>,
}

/// `ThreadItem`'s `agentMessage`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ThreadItemAgentMessage {
    pub id: String,
    pub text: String,
    pub phase: Option<MessagePhase>,
    pub memory_citation: Option<MemoryCitation>,
    pub delivery: Option<AgentMessageDelivery>,
    pub questions: Option<Vec<AsyncUserInputQuestion>>,
}

/// `ThreadItem`'s `functionCallOutput`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ThreadItemFunctionCallOutput {
    pub id: String,
    pub name: String,
    pub namespace: Option<String>,
    pub output: FunctionCallOutputBody,
}

/// `ThreadItem`'s `plan`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ThreadItemPlan {
    pub id: String,
    pub text: String,
}

/// `ThreadItem`'s `reasoning`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ThreadItemReasoning {
    pub id: String,
    pub summary: Vec<String>,
    pub content: Vec<String>,
}

/// `ThreadItem`'s `commandExecution`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ThreadItemCommandExecution {
    pub id: String,
    /// Trusted first-party plugin id when this command resolves to one plugin script.
    pub plugin_id: Option<String>,
    /// Safe plugin-relative path when this command resolves to one plugin script.
    pub script_path: Option<String>,
    /// The command to be executed.
    pub command: String,
    /// The command's working directory.
    pub cwd: LegacyAppPathString,
    /// Identifier for the underlying PTY process (when available).
    pub process_id: Option<String>,
    pub source: CommandExecutionSource,
    pub status: CommandExecutionStatus,
    /// A best-effort parsing of the command to understand the action(s) it will perform.
    /// This returns a list of CommandAction objects because a single shell command may
    /// be composed of many commands piped together.
    pub command_actions: Vec<CommandAction>,
    /// The command's output, aggregated from stdout and stderr.
    pub aggregated_output: Option<String>,
    /// The command's exit code.
    pub exit_code: Option<i64>,
    /// The duration of the command execution in milliseconds.
    pub duration_ms: Option<i64>,
}

/// `ThreadItem`'s `fileChange`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ThreadItemFileChange {
    pub id: String,
    pub changes: Vec<FileUpdateChange>,
    pub status: PatchApplyStatus,
}

/// `ThreadItem`'s `mcpToolCall`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ThreadItemMcpToolCall {
    pub id: String,
    pub server: String,
    pub tool: String,
    pub status: McpToolCallStatus,
    pub arguments: JsonValue,
    pub app_context: Option<McpToolCallAppContext>,
    /// Deprecated: use `appContext.resourceUri` instead.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mcp_app_resource_uri: Option<String>,
    pub plugin_id: Option<String>,
    pub read_only_hint: Option<bool>,
    pub result: Option<McpToolCallResult>,
    pub error: Option<McpToolCallError>,
    /// The duration of the MCP tool call in milliseconds.
    pub duration_ms: Option<i64>,
}

/// `ThreadItem`'s `dynamicToolCall`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ThreadItemDynamicToolCall {
    pub id: String,
    pub namespace: Option<String>,
    pub tool: String,
    pub arguments: JsonValue,
    pub status: DynamicToolCallStatus,
    pub content_items: Option<Vec<DynamicToolCallOutputContentItem>>,
    pub success: Option<bool>,
    /// The duration of the dynamic tool call in milliseconds.
    pub duration_ms: Option<i64>,
}

/// `ThreadItem`'s `collabAgentToolCall`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ThreadItemCollabAgentToolCall {
    /// Unique identifier for this collab tool call.
    pub id: String,
    /// Name of the collab tool that was invoked.
    pub tool: CollabAgentTool,
    /// Current status of the collab tool call.
    pub status: CollabAgentToolCallStatus,
    /// Thread ID of the agent issuing the collab request.
    pub sender_thread_id: String,
    /// Thread ID of the receiving agent, when applicable. In case of spawn operation,
    /// this corresponds to the newly spawned agent.
    pub receiver_thread_ids: Vec<String>,
    /// Prompt text sent as part of the collab tool call, when available.
    pub prompt: Option<String>,
    /// Model requested for the spawned agent, when applicable.
    pub model: Option<String>,
    /// Reasoning effort requested for the spawned agent, when applicable.
    pub reasoning_effort: Option<ReasoningEffort>,
    /// Last known status of the target agents, when available.
    pub agents_states: IndexMap<String, CollabAgentState>,
}

/// `ThreadItem`'s `subAgentActivity`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ThreadItemSubAgentActivity {
    pub id: String,
    pub kind: SubAgentActivityKind,
    pub agent_thread_id: String,
    pub agent_path: String,
}

/// `ThreadItem`'s `imageView`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ThreadItemImageView {
    pub id: String,
    pub path: LegacyAppPathString,
}

/// `ThreadItem`'s `enteredReviewMode`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ThreadItemEnteredReviewMode {
    pub id: String,
    pub review: String,
}

/// `ThreadItem`'s `exitedReviewMode`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ThreadItemExitedReviewMode {
    pub id: String,
    pub review: String,
}

/// `ThreadItem`'s `contextCompaction`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ThreadItemContextCompaction {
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
