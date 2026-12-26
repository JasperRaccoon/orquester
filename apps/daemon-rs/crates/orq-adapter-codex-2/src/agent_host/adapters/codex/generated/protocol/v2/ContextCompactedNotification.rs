//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ContextCompactedNotification.ts
use serde::{Deserialize, Serialize};

/// Deprecated: Use `ContextCompaction` item type instead.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ContextCompactedNotification {
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub thread_id: String,
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub turn_id: String,
}
