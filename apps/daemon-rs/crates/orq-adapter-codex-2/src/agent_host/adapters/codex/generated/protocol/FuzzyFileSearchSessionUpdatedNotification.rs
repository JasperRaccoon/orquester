//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/FuzzyFileSearchSessionUpdatedNotification.ts
use serde::{Deserialize, Serialize};
use orq_adapter_codex_1::agent_host::adapters::codex::generated::protocol::FuzzyFileSearchResult;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct FuzzyFileSearchSessionUpdatedNotification {
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub session_id: String,
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub query: String,
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub files: Vec<FuzzyFileSearchResult>,
}
