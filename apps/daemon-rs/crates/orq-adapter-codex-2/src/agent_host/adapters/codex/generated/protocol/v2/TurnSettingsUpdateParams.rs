//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/TurnSettingsUpdateParams.ts
use serde::{Deserialize, Serialize};
use orq_adapter_codex_1::agent_host::adapters::codex::generated::protocol::{ReasoningEffort, ReasoningSummary};
use orq_adapter_codex_1::agent_host::adapters::codex::generated::protocol::v2::ApprovalsReviewer;

/// Experimental settings changes for one running turn, not future turns.
/// Unsupported fields are rejected rather than silently ignored.
/// Any live task kind may accept publication. Child sessions and consumers of
/// frozen initial settings are unchanged.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct TurnSettingsUpdateParams {
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub thread_id: String,
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub turn_id: String,
    /// Changes the active turn's reviewer without changing future thread settings.
    /// Already captured steps and pending approvals retain their original reviewer.
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub approvals_reviewer: Option<Option<ApprovalsReviewer>>,
    /// Omission or `null` leaves the model unchanged.
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub model: Option<Option<String>>,
    /// Omission or `null` leaves the effort unchanged.
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub effort: Option<Option<ReasoningEffort>>,
    /// Omission or `null` leaves the summary preference unchanged.
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub summary: Option<Option<ReasoningSummary>>,
    /// `null` clears the requested tier; omission leaves it unchanged.
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub service_tier: Option<Option<String>>,
}
