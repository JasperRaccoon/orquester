//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/FileChangeOutputDeltaNotification.ts
use serde::{Deserialize, Serialize};

/// Deprecated legacy notification for `apply_patch` textual output.
///
/// The server no longer emits this notification.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct FileChangeOutputDeltaNotification {
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub thread_id: String,
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub turn_id: String,
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub item_id: String,
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub delta: String,
}
