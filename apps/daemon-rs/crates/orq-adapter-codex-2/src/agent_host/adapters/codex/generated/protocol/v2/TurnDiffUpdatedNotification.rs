//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/TurnDiffUpdatedNotification.ts
use serde::{Deserialize, Serialize};

/// Notification that the turn-level unified diff has changed.
/// Contains the latest aggregated diff across all file changes in the turn.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct TurnDiffUpdatedNotification {
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub thread_id: String,
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub turn_id: String,
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub diff: String,
}
