//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ReasoningSummaryTextDeltaNotification.ts
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ReasoningSummaryTextDeltaNotification {
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub thread_id: String,
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub turn_id: String,
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub item_id: String,
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub delta: String,
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub summary_index: i64,
}
