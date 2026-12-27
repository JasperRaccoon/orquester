//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/RateLimitResetCredit.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::v2::{RateLimitResetCreditStatus, RateLimitResetType};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct RateLimitResetCredit {
    /// Opaque backend identifier for this reset credit.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub id: String,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub reset_type: RateLimitResetType,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub status: RateLimitResetCreditStatus,
    /// Unix timestamp in seconds when the credit was granted.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub granted_at: i64,
    /// Unix timestamp in seconds when the credit expires, or `null` if it does not expire.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub expires_at: Option<i64>,
    /// Backend-provided display title for this credit, or `null` when unavailable.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub title: Option<String>,
    /// Backend-provided display description for this credit, or `null` when unavailable.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub description: Option<String>,
}
