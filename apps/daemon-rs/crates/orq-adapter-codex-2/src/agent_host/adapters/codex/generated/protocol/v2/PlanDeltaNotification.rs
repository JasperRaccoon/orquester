//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/PlanDeltaNotification.ts
use serde::{Deserialize, Serialize};

/// EXPERIMENTAL - proposed plan streaming deltas for plan items. Clients should
/// not assume concatenated deltas match the completed plan item content.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PlanDeltaNotification {
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub thread_id: String,
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub turn_id: String,
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub item_id: String,
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub delta: String,
}
