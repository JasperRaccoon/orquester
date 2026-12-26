//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/RateLimitSnapshot.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::PlanType;
use crate::agent_host::adapters::codex::generated::protocol::v2::{CreditsSnapshot, RateLimitReachedType, RateLimitWindow, SpendControlLimitSnapshot};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct RateLimitSnapshot {
    pub limit_id: Option<String>,
    pub limit_name: Option<String>,
    /// Normal model whose display name and reasoning options describe this quota alias.
    pub normal_model_slug: Option<String>,
    pub primary: Option<RateLimitWindow>,
    pub secondary: Option<RateLimitWindow>,
    pub credits: Option<CreditsSnapshot>,
    pub individual_limit: Option<SpendControlLimitSnapshot>,
    /// Backend-reported spend-control state. `None` is unavailable, not a sparse-update recovery.
    pub spend_control_reached: Option<bool>,
    pub plan_type: Option<PlanType>,
    pub rate_limit_reached_type: Option<RateLimitReachedType>,
}
