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
    #[serde(deserialize_with = "crate::lenient::field")]
    pub model: Option<String>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub review_model: Option<String>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub model_context_window: Option<i64>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub model_auto_compact_token_limit: Option<i64>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub model_auto_compact_token_limit_scope: Option<AutoCompactTokenLimitScope>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub model_provider: Option<String>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub approval_policy: Option<AskForApproval>,
    /// [UNSTABLE] Optional default for where approval requests are routed for
    /// review.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub approvals_reviewer: Option<ApprovalsReviewer>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub sandbox_mode: Option<SandboxMode>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub sandbox_workspace_write: Option<SandboxWorkspaceWrite>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub forced_chatgpt_workspace_id: Option<ForcedChatgptWorkspaceIds>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub forced_login_method: Option<ForcedLoginMethod>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub web_search: Option<WebSearchMode>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub tools: Option<ToolsV2>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub instructions: Option<String>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub developer_instructions: Option<String>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub compact_prompt: Option<String>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub model_reasoning_effort: Option<ReasoningEffort>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub model_reasoning_summary: Option<ReasoningSummary>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub model_verbosity: Option<Verbosity>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub service_tier: Option<String>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub analytics: Option<AnalyticsConfig>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub apps: Option<AppsConfig>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub browser_use: Option<BrowserUseConfig>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub computer_use: Option<ComputerUseConfig>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub desktop: Option<IndexMap<String, JsonValue>>,
    /// Every other key.
    #[serde(flatten)]
    pub extra: IndexMap<String, Value>,
}
