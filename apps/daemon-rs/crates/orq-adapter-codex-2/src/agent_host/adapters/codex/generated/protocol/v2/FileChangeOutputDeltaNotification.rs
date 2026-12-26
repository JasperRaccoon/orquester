//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/FileChangeOutputDeltaNotification.ts
use serde::{Deserialize, Serialize};

/// Deprecated legacy notification for `apply_patch` textual output.
///
/// The server no longer emits this notification.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct FileChangeOutputDeltaNotification {
    pub thread_id: String,
    pub turn_id: String,
    pub item_id: String,
    pub delta: String,
}
