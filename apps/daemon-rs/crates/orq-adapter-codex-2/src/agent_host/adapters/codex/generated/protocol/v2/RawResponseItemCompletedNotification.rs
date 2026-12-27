//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/RawResponseItemCompletedNotification.ts
use serde::{Deserialize, Serialize};
use orq_adapter_codex_1::agent_host::adapters::codex::generated::protocol::ResponseItem;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct RawResponseItemCompletedNotification {
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub thread_id: String,
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub turn_id: String,
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub item: ResponseItem,
}
