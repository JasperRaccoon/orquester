//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/StrictReviewRequiredNotification.ts
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct StrictReviewRequiredNotification {
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub thread_id: String,
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub turn_id: String,
    /// Unix timestamp (in milliseconds) when this review started.
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub started_at_ms: i64,
}
