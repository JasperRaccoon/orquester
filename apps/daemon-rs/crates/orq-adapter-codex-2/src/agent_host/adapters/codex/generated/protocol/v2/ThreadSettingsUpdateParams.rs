//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ThreadSettingsUpdateParams.ts
use serde::{Deserialize, Serialize};
use orq_adapter_codex_1::agent_host::adapters::codex::generated::protocol::{CollaborationMode, MultiAgentMode, Personality, ReasoningEffort, ReasoningSummary};
use orq_adapter_codex_1::agent_host::adapters::codex::generated::protocol::v2::{ApprovalsReviewer, AskForApproval, SandboxPolicy};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ThreadSettingsUpdateParams {
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub thread_id: String,
    /// Override the working directory for subsequent turns.
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub cwd: Option<Option<String>>,
    /// Override the approval policy for subsequent turns.
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub approval_policy: Option<Option<AskForApproval>>,
    /// Override where approval requests are routed for subsequent turns.
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub approvals_reviewer: Option<Option<ApprovalsReviewer>>,
    /// Override the sandbox policy for subsequent turns.
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub sandbox_policy: Option<Option<SandboxPolicy>>,
    /// Select a named permissions profile id for subsequent turns. Cannot be
    /// combined with `sandboxPolicy`.
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub permissions: Option<Option<String>>,
    /// Override the model for subsequent turns.
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub model: Option<Option<String>>,
    /// Override the service tier for subsequent turns. `null` clears the
    /// current service tier; omission leaves it unchanged.
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub service_tier: Option<Option<String>>,
    /// Override the reasoning effort for subsequent turns.
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub effort: Option<Option<ReasoningEffort>>,
    /// Override the reasoning summary for subsequent turns.
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub summary: Option<Option<ReasoningSummary>>,
    /// EXPERIMENTAL - Set a pre-set collaboration mode for subsequent turns.
    ///
    /// For `collaboration_mode.settings.developer_instructions`, `null` means
    /// "use the built-in instructions for the selected mode".
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub collaboration_mode: Option<Option<CollaborationMode>>,
    /// @deprecated Ignored. Use `effort: "ultra"` for proactive multi-agent behavior.
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub multi_agent_mode: Option<Option<MultiAgentMode>>,
    /// Override the personality for subsequent turns.
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub personality: Option<Option<Personality>>,
}
