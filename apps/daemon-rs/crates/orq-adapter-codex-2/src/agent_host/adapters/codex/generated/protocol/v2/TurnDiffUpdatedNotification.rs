//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/TurnDiffUpdatedNotification.ts
use serde::{Deserialize, Serialize};

/// Notification that the turn-level unified diff has changed.
/// Contains the latest aggregated diff across all file changes in the turn.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct TurnDiffUpdatedNotification {
    pub thread_id: String,
    pub turn_id: String,
    pub diff: String,
}
