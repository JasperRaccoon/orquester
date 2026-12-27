//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/GetAccountRateLimitsParams.ts
use serde::{Deserialize, Serialize};

/// Usage-read capabilities of the requesting client, never inferred from its experiment arm.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct GetAccountRateLimitsParams {
    /// The client supports automatic Luna Reserve fallback. For eligible ChatGPT CLI users,
    /// allow the backend to record experiment exposure after ordinary usage is blocked.
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field", skip_serializing_if = "Option::is_none")]
    pub supports_luna_reserve: Option<bool>,
    /// Skip the separate reset-credit detail lookup for background usage polls. The usage
    /// response still includes the available count; omitted/false preserves detailed reads.
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field", skip_serializing_if = "Option::is_none")]
    pub exclude_reset_credit_details: Option<bool>,
}
