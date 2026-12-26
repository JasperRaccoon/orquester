//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ThreadSettings.ts
use serde::{Deserialize, Serialize};
use orq_adapter_codex_1::agent_host::adapters::codex::generated::protocol::{AbsolutePathBuf, CollaborationMode, MultiAgentMode, Personality, ReasoningEffort, ReasoningSummary};
use orq_adapter_codex_1::agent_host::adapters::codex::generated::protocol::v2::{ActivePermissionProfile, ApprovalsReviewer, AskForApproval, SandboxPolicy};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ThreadSettings {
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub cwd: AbsolutePathBuf,
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub approval_policy: AskForApproval,
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub approvals_reviewer: ApprovalsReviewer,
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub sandbox_policy: SandboxPolicy,
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub active_permission_profile: Option<ActivePermissionProfile>,
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub model: String,
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub model_provider: String,
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub service_tier: Option<String>,
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub effort: Option<ReasoningEffort>,
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub summary: Option<ReasoningSummary>,
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub collaboration_mode: CollaborationMode,
    /// @deprecated Always `explicitRequestOnly`. Use `effort` for Ultra behavior.
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub multi_agent_mode: MultiAgentMode,
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub personality: Option<Personality>,
}
