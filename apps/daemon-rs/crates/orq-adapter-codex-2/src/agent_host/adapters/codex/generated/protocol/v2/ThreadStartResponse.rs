//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ThreadStartResponse.ts
use serde::{Deserialize, Serialize};
use orq_adapter_codex_1::agent_host::adapters::codex::generated::protocol::{AbsolutePathBuf, LegacyAppPathString, MultiAgentMode, ReasoningEffort};
use orq_adapter_codex_1::agent_host::adapters::codex::generated::protocol::v2::{ActivePermissionProfile, ApprovalsReviewer, AskForApproval, SandboxPolicy, Thread};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ThreadStartResponse {
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub thread: Thread,
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub model: String,
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub model_provider: String,
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub service_tier: Option<String>,
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub cwd: AbsolutePathBuf,
    /// Thread-scoped runtime workspace roots used to materialize
    /// `:workspace_roots`.
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub runtime_workspace_roots: Vec<AbsolutePathBuf>,
    /// Environment-native paths to instruction source files currently loaded for this thread.
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub instruction_sources: Vec<LegacyAppPathString>,
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub approval_policy: AskForApproval,
    /// Reviewer currently used for approval requests on this thread.
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub approvals_reviewer: ApprovalsReviewer,
    /// Legacy sandbox policy retained for compatibility. Experimental clients
    /// should prefer `activePermissionProfile` for profile provenance.
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub sandbox: SandboxPolicy,
    /// Named or implicit built-in profile that produced the active
    /// permissions, when known.
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub active_permission_profile: Option<ActivePermissionProfile>,
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub reasoning_effort: Option<ReasoningEffort>,
    /// @deprecated Always `explicitRequestOnly`. Use `reasoningEffort` for Ultra behavior.
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub multi_agent_mode: MultiAgentMode,
}
