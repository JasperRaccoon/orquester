//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/WarningNotification.ts
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct WarningNotification {
    /// Optional thread target when the warning applies to a specific thread.
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub thread_id: Option<String>,
    /// Concise warning message for the user.
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub message: String,
}
