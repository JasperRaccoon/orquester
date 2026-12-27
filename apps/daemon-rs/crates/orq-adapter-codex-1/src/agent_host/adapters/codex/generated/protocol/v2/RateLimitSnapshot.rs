//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/RateLimitSnapshot.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::PlanType;
use crate::agent_host::adapters::codex::generated::protocol::v2::{CreditsSnapshot, RateLimitReachedType, RateLimitWindow, SpendControlLimitSnapshot};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct RateLimitSnapshot {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub limit_id: Option<String>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub limit_name: Option<String>,
    /// Normal model whose display name and reasoning options describe this quota alias.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub normal_model_slug: Option<String>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub primary: Option<RateLimitWindow>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub secondary: Option<RateLimitWindow>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub credits: Option<CreditsSnapshot>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub individual_limit: Option<SpendControlLimitSnapshot>,
    /// Backend-reported spend-control state. `None` is unavailable, not a sparse-update recovery.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub spend_control_reached: Option<bool>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub plan_type: Option<PlanType>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub rate_limit_reached_type: Option<RateLimitReachedType>,
}
