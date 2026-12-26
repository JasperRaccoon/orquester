//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ItemStartedNotification.ts
use serde::{Deserialize, Serialize};
use orq_adapter_codex_1::agent_host::adapters::codex::generated::protocol::v2::ThreadItem;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ItemStartedNotification {
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub item: ThreadItem,
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub thread_id: String,
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub turn_id: String,
    /// Unix timestamp (in milliseconds) when this item lifecycle started.
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub started_at_ms: i64,
}
