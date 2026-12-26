//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ThreadNameUpdatedNotification.ts
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ThreadNameUpdatedNotification {
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub thread_id: String,
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field", skip_serializing_if = "Option::is_none")]
    pub thread_name: Option<String>,
}
