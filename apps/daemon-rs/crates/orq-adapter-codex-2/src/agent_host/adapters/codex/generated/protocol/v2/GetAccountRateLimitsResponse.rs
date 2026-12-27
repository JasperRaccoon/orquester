//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/GetAccountRateLimitsResponse.ts
use serde::{Deserialize, Serialize};
use indexmap::IndexMap;
use orq_adapter_codex_1::agent_host::adapters::codex::generated::protocol::serde_json::JsonValue;
use orq_adapter_codex_1::agent_host::adapters::codex::generated::protocol::v2::{RateLimitResetCreditsSummary, RateLimitSnapshot};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct GetAccountRateLimitsResponse {
    /// Backend permission for ordinary included usage, validated against the active account.
    /// Null means unavailable; clients must not infer recovery from percentages or reset times.
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub ordinary_usage_allowed: Option<bool>,
    /// Backward-compatible single-bucket view; mirrors the historical payload.
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub rate_limits: RateLimitSnapshot,
    /// Multi-bucket view keyed by metered `limit_id` (for example, `codex`).
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub rate_limits_by_limit_id: Option<IndexMap<String, RateLimitSnapshot>>,
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub rate_limit_reset_credits: Option<RateLimitResetCreditsSummary>,
    /// Account associated with this usage snapshot, when supplied by the backend.
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub account_id: Option<String>,
    /// Optional backend-owned banner from the same usage read. Its nested keys retain the
    /// backend's snake_case contract; an absent banner leaves the client's existing UI unchanged.
    pub rate_limit_upsell: Option<JsonValue>,
}
