//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/GuardianWarningNotification.ts
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct GuardianWarningNotification {
    /// Thread target for the guardian warning.
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub thread_id: String,
    /// Concise guardian warning message for the user.
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub message: String,
}
