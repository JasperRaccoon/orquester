//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/Config.ts
use serde::{Deserialize, Serialize};
use ::serde_json::Value;
use indexmap::IndexMap;
use crate::agent_host::adapters::codex::generated::protocol::{AutoCompactTokenLimitScope, ForcedLoginMethod, ReasoningEffort, ReasoningSummary, Verbosity, WebSearchMode};
use crate::agent_host::adapters::codex::generated::protocol::serde_json::JsonValue;
use crate::agent_host::adapters::codex::generated::protocol::v2::{AnalyticsConfig, ApprovalsReviewer, AppsConfig, AskForApproval, BrowserUseConfig, ComputerUseConfig, ForcedChatgptWorkspaceIds, SandboxMode, SandboxWorkspaceWrite, ToolsV2};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub model: Option<String>,
    pub review_model: Option<String>,
    pub model_context_window: Option<i64>,
    pub model_auto_compact_token_limit: Option<i64>,
    pub model_auto_compact_token_limit_scope: Option<AutoCompactTokenLimitScope>,
    pub model_provider: Option<String>,
    pub approval_policy: Option<AskForApproval>,
    /// [UNSTABLE] Optional default for where approval requests are routed for
    /// review.
    pub approvals_reviewer: Option<ApprovalsReviewer>,
    pub sandbox_mode: Option<SandboxMode>,
    pub sandbox_workspace_write: Option<SandboxWorkspaceWrite>,
    pub forced_chatgpt_workspace_id: Option<ForcedChatgptWorkspaceIds>,
    pub forced_login_method: Option<ForcedLoginMethod>,
    pub web_search: Option<WebSearchMode>,
    pub tools: Option<ToolsV2>,
    pub instructions: Option<String>,
    pub developer_instructions: Option<String>,
    pub compact_prompt: Option<String>,
    pub model_reasoning_effort: Option<ReasoningEffort>,
    pub model_reasoning_summary: Option<ReasoningSummary>,
    pub model_verbosity: Option<Verbosity>,
    pub service_tier: Option<String>,
    pub analytics: Option<AnalyticsConfig>,
    pub apps: Option<AppsConfig>,
    pub browser_use: Option<BrowserUseConfig>,
    pub computer_use: Option<ComputerUseConfig>,
    pub desktop: Option<IndexMap<String, JsonValue>>,
    /// Every other key.
    #[serde(flatten)]
    pub extra: IndexMap<String, Value>,
}
