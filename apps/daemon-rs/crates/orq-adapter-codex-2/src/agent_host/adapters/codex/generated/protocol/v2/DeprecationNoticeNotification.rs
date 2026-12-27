//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/DeprecationNoticeNotification.ts
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DeprecationNoticeNotification {
    /// Concise summary of what is deprecated.
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub summary: String,
    /// Optional extra guidance, such as migration steps or rationale.
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub details: Option<String>,
}
