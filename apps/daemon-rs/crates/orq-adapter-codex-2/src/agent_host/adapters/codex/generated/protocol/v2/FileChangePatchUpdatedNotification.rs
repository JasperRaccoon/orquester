//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/FileChangePatchUpdatedNotification.ts
use serde::{Deserialize, Serialize};
use orq_adapter_codex_1::agent_host::adapters::codex::generated::protocol::v2::FileUpdateChange;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct FileChangePatchUpdatedNotification {
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub thread_id: String,
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub turn_id: String,
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub item_id: String,
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub changes: Vec<FileUpdateChange>,
}
