//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ThreadRealtimeClosedNotification.ts
use serde::{Deserialize, Serialize};

/// EXPERIMENTAL - emitted when thread realtime transport closes.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ThreadRealtimeClosedNotification {
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub thread_id: String,
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub reason: Option<String>,
}
