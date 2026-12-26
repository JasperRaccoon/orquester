//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ThreadSettings.ts
use serde::{Deserialize, Serialize};
use orq_adapter_codex_1::agent_host::adapters::codex::generated::protocol::{AbsolutePathBuf, CollaborationMode, MultiAgentMode, Personality, ReasoningEffort, ReasoningSummary};
use orq_adapter_codex_1::agent_host::adapters::codex::generated::protocol::v2::{ActivePermissionProfile, ApprovalsReviewer, AskForApproval, SandboxPolicy};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ThreadSettings {
    pub cwd: AbsolutePathBuf,
    pub approval_policy: AskForApproval,
    pub approvals_reviewer: ApprovalsReviewer,
    pub sandbox_policy: SandboxPolicy,
    pub active_permission_profile: Option<ActivePermissionProfile>,
    pub model: String,
    pub model_provider: String,
    pub service_tier: Option<String>,
    pub effort: Option<ReasoningEffort>,
    pub summary: Option<ReasoningSummary>,
    pub collaboration_mode: CollaborationMode,
    /// @deprecated Always `explicitRequestOnly`. Use `effort` for Ultra behavior.
    pub multi_agent_mode: MultiAgentMode,
    pub personality: Option<Personality>,
}
